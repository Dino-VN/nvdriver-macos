// SPDX-License-Identifier: MIT
//
// Clean-room LLVM Bitcode Module / Type / Constant / Metadata / Function parser
// and Apple AIR compute kernel metadata extractor.
//
// Record codes follow LLVM's LLVMBitCodes.h and BitCodeFormat.html, verified
// empirically against macOS 26.7 GPUCompiler.framework 32023 (AIR 2.8) output.

#![forbid(unsafe_code)]

use std::collections::HashMap;

use crate::bitstream::{
    decode_signed_vbr, err, parse_bitstream, BitCursor, Block, Result, CONSTANTS_BLOCK_ID,
    FUNCTION_BLOCK_ID, METADATA_BLOCK_ID, MODULE_BLOCK_ID, STRTAB_BLOCK_ID, TYPE_BLOCK_ID_NEW,
    VALUE_SYMTAB_BLOCK_ID,
};
use crate::ir::{
    AirAccess, AirArg, AirArgKind, AirBlock, AirConstant, AirGlobal, AirInstr, AirInstrKind,
    AirKernel, AirMeshMetadata, AirMeshTopology, AirModule, AirType, AirValue,
};

// MODULE_BLOCK record codes
const MODULE_CODE_VERSION: u32 = 1;
const MODULE_CODE_TRIPLE: u32 = 2;
const MODULE_CODE_DATALAYOUT: u32 = 3;
const MODULE_CODE_GLOBALVAR: u32 = 7;
const MODULE_CODE_FUNCTION: u32 = 8;

// TYPE_BLOCK_ID_NEW record codes
const TYPE_CODE_NUMENTRY: u32 = 1;
const TYPE_CODE_VOID: u32 = 2;
const TYPE_CODE_FLOAT: u32 = 3;
const TYPE_CODE_DOUBLE: u32 = 4;
const TYPE_CODE_LABEL: u32 = 5;
const TYPE_CODE_OPAQUE: u32 = 6;
const TYPE_CODE_INTEGER: u32 = 7;
const TYPE_CODE_POINTER: u32 = 8;
const TYPE_CODE_HALF: u32 = 10;
const TYPE_CODE_ARRAY: u32 = 11;
const TYPE_CODE_VECTOR: u32 = 12;
const TYPE_CODE_METADATA: u32 = 16;
const TYPE_CODE_STRUCT_ANON: u32 = 18;
const TYPE_CODE_STRUCT_NAME: u32 = 19;
const TYPE_CODE_STRUCT_NAMED: u32 = 20;
const TYPE_CODE_FUNCTION: u32 = 21;
const TYPE_CODE_BFLOAT: u32 = 23;
const TYPE_CODE_OPAQUE_POINTER: u32 = 25;

// CONSTANTS_BLOCK record codes
const CST_CODE_SETTYPE: u32 = 1;
const CST_CODE_NULL: u32 = 2;
const CST_CODE_UNDEF: u32 = 3;
const CST_CODE_INTEGER: u32 = 4;
const CST_CODE_WIDE_INTEGER: u32 = 5;
const CST_CODE_FLOAT: u32 = 6;
const CST_CODE_AGGREGATE: u32 = 7;
const CST_CODE_CE_GEP_OLD: u32 = 12;
const CST_CODE_CE_INBOUNDS_GEP: u32 = 20;
const CST_CODE_DATA: u32 = 22;
const CST_CODE_POISON: u32 = 26;

// METADATA_BLOCK record codes
const METADATA_STRING_OLD: u32 = 1;
const METADATA_VALUE: u32 = 2;
const METADATA_NODE: u32 = 3;
const METADATA_NAME: u32 = 4;
const METADATA_DISTINCT_NODE: u32 = 5;
const METADATA_NAMED_NODE: u32 = 10;
const METADATA_STRINGS: u32 = 35;

// FUNCTION_BLOCK record codes
const FUNC_CODE_DECLAREBLOCKS: u32 = 1;
const FUNC_CODE_INST_BINOP: u32 = 2;
const FUNC_CODE_INST_CAST: u32 = 3;
const FUNC_CODE_INST_SELECT: u32 = 5;
const FUNC_CODE_INST_EXTRACTELT: u32 = 6;
const FUNC_CODE_INST_INSERTELT: u32 = 7;
const FUNC_CODE_INST_SHUFFLEVEC: u32 = 8;
const FUNC_CODE_INST_RET: u32 = 10;
const FUNC_CODE_INST_BR: u32 = 11;
const FUNC_CODE_INST_SWITCH: u32 = 12;
const FUNC_CODE_INST_UNREACHABLE: u32 = 15;
const FUNC_CODE_INST_PHI: u32 = 16;
const FUNC_CODE_INST_ALLOCA: u32 = 19;
const FUNC_CODE_INST_LOAD: u32 = 20;
const FUNC_CODE_INST_EXTRACTVAL: u32 = 26;
const FUNC_CODE_INST_INSERTVAL: u32 = 27;
const FUNC_CODE_INST_CMP2: u32 = 28;
const FUNC_CODE_INST_VSELECT: u32 = 29;
const FUNC_CODE_INST_CALL: u32 = 34;
const FUNC_CODE_INST_GEP: u32 = 43;
const FUNC_CODE_INST_STORE: u32 = 44;
const FUNC_CODE_INST_UNOP: u32 = 56;
const FUNC_CODE_INST_FREEZE: u32 = 58;

// VALUE_SYMTAB record codes
const VST_CODE_ENTRY: u32 = 1;
const VST_CODE_FNENTRY: u32 = 3;

#[derive(Debug, Clone)]
pub(crate) enum MdNode {
    String(String),
    Value { _ty_id: u32, val_id: u32 },
    Tuple(Vec<Option<usize>>), // 0 in bitcode = None (null), n > 0 => Some(n - 1)
    Other,
}

#[derive(Debug, Clone)]
pub(crate) struct FuncDecl {
    pub(crate) name: String,
    pub(crate) value_id: u32,
    pub(crate) func_ty: AirType,
    pub(crate) is_proto: bool,
}

fn decode_alignment(encoded: u64) -> Result<u32> {
    match encoded {
        0 => Ok(0),
        1..=32 => Ok(1 << (encoded - 1)),
        _ => Err(err("invalid AIR alignment")),
    }
}

fn ops_to_string(ops: &[u64]) -> String {
    let bytes: Vec<u8> = ops.iter().map(|&v| (v & 0xFF) as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn parse_types(block: &Block) -> Result<Vec<AirType>> {
    let mut types: Vec<AirType> = Vec::new();
    let mut pending_struct_name: Option<String> = None;

    for rec in block.records() {
        match rec.code {
            TYPE_CODE_NUMENTRY => {
                if let Some(&n) = rec.ops.first() {
                    types.reserve(n as usize);
                }
            }
            TYPE_CODE_VOID => types.push(AirType::Void),
            TYPE_CODE_HALF => types.push(AirType::Half),
            TYPE_CODE_BFLOAT => types.push(AirType::BFloat),
            TYPE_CODE_FLOAT => types.push(AirType::Float),
            TYPE_CODE_DOUBLE => types.push(AirType::Double),
            TYPE_CODE_LABEL | TYPE_CODE_METADATA => types.push(AirType::Label),
            TYPE_CODE_OPAQUE => types.push(AirType::Opaque),
            TYPE_CODE_INTEGER => {
                let bits = *rec.ops.first().unwrap_or(&32) as u32;
                types.push(AirType::Int(bits));
            }
            TYPE_CODE_POINTER => {
                let pointee_id = *rec.ops.first().unwrap_or(&0) as usize;
                let addr_space = *rec.ops.get(1).unwrap_or(&0) as u32;
                let pointee = types.get(pointee_id).cloned().unwrap_or(AirType::Opaque);
                types.push(AirType::Pointer {
                    pointee: Box::new(pointee),
                    addr_space,
                });
            }
            TYPE_CODE_OPAQUE_POINTER => {
                let addr_space = *rec.ops.first().unwrap_or(&0) as u32;
                types.push(AirType::Pointer {
                    pointee: Box::new(AirType::Opaque),
                    addr_space,
                });
            }
            TYPE_CODE_VECTOR => {
                let len = *rec.ops.first().unwrap_or(&1) as u32;
                let elem_id = *rec.ops.get(1).unwrap_or(&0) as usize;
                let elem = types.get(elem_id).cloned().unwrap_or(AirType::Opaque);
                types.push(AirType::Vector {
                    elem: Box::new(elem),
                    len,
                });
            }
            TYPE_CODE_ARRAY => {
                let len = *rec.ops.first().unwrap_or(&0);
                let elem_id = *rec.ops.get(1).unwrap_or(&0) as usize;
                let elem = types.get(elem_id).cloned().unwrap_or(AirType::Opaque);
                types.push(AirType::Array {
                    elem: Box::new(elem),
                    len,
                });
            }
            TYPE_CODE_STRUCT_NAME => {
                pending_struct_name = Some(ops_to_string(&rec.ops));
            }
            TYPE_CODE_STRUCT_ANON | TYPE_CODE_STRUCT_NAMED => {
                let packed = *rec.ops.first().unwrap_or(&0) != 0;
                let fields: Vec<AirType> = rec
                    .ops
                    .iter()
                    .skip(1)
                    .map(|&id| types.get(id as usize).cloned().unwrap_or(AirType::Opaque))
                    .collect();
                let name = if rec.code == TYPE_CODE_STRUCT_NAMED {
                    pending_struct_name.take()
                } else {
                    None
                };
                types.push(AirType::Struct {
                    name,
                    fields,
                    packed,
                });
            }
            TYPE_CODE_FUNCTION => {
                let vararg = *rec.ops.first().unwrap_or(&0) != 0;
                let ret_id = *rec.ops.get(1).unwrap_or(&0) as usize;
                let ret = types.get(ret_id).cloned().unwrap_or(AirType::Void);
                let params: Vec<AirType> = rec
                    .ops
                    .iter()
                    .skip(2)
                    .map(|&id| types.get(id as usize).cloned().unwrap_or(AirType::Opaque))
                    .collect();
                types.push(AirType::Function {
                    ret: Box::new(ret),
                    params,
                    vararg,
                });
            }
            _ => {
                // Keep type indices aligned for any unhandled type record.
                types.push(AirType::Opaque);
            }
        }
    }
    Ok(types)
}

fn parse_constants(block: &Block, types: &[AirType], values: &mut Vec<AirValue>) -> Result<()> {
    let mut cur_ty = AirType::Int(32);

    for rec in block.records() {
        let first = rec.ops.first().copied().unwrap_or(0);
        let constant = match rec.code {
            CST_CODE_SETTYPE => {
                cur_ty = types
                    .get(first as usize)
                    .cloned()
                    .unwrap_or(AirType::Opaque);
                continue;
            }
            CST_CODE_NULL => AirConstant::Null,
            CST_CODE_UNDEF | CST_CODE_POISON => AirConstant::Undef,
            CST_CODE_INTEGER | CST_CODE_WIDE_INTEGER => AirConstant::Int(decode_signed_vbr(first)),
            CST_CODE_FLOAT => match cur_ty {
                AirType::Half | AirType::BFloat => AirConstant::Float16Bits(first as u16),
                AirType::Float => AirConstant::Float32(f32::from_bits(first as u32)),
                AirType::Double => AirConstant::Float64(f64::from_bits(first)),
                _ => AirConstant::Unsupported(rec.code),
            },
            CST_CODE_AGGREGATE => {
                AirConstant::Aggregate(rec.ops.iter().map(|&v| v as u32).collect())
            }
            CST_CODE_DATA => AirConstant::Data(rec.ops.clone()),
            CST_CODE_CE_GEP_OLD | CST_CODE_CE_INBOUNDS_GEP => {
                // LLVM BitcodeReader.cpp: optional element type, then absolute
                // (type, value) pairs for the base pointer and indices.
                let (elem, ops) = if rec.ops.len() % 2 == 1 {
                    (types.get(first as usize), &rec.ops[1..])
                } else {
                    let elem = match types.get(first as usize) {
                        Some(AirType::Pointer { pointee, .. }) => Some(pointee.as_ref()),
                        _ => None,
                    };
                    (elem, rec.ops.as_slice())
                };
                if ops.len() < 2 {
                    return Err(err("constant GEP missing base pointer"));
                }
                AirConstant::Gep {
                    src_elem_ty: elem.cloned().unwrap_or(AirType::Opaque),
                    ptr: ops[1] as u32,
                    indices: ops[2..]
                        .as_chunks::<2>().0.iter()
                        .map(|pair| pair[1] as u32)
                        .collect(),
                }
            }
            // Preserve numbering and reject the constant if lowering uses it.
            _ => AirConstant::Unsupported(rec.code),
        };
        values.push(AirValue {
            constant: Some(constant),
            ..AirValue::ssa(cur_ty.clone())
        });
    }
    Ok(())
}

fn decode_metadata_strings(num_strings: usize, str_off: usize, blob: &[u8]) -> Result<Vec<String>> {
    if str_off > blob.len() {
        return Err(err("METADATA_STRINGS offset exceeds blob length"));
    }
    let mut br = BitCursor::new(&blob[..str_off]);
    let mut lengths = Vec::with_capacity(num_strings);
    for _ in 0..num_strings {
        lengths.push(br.read_vbr(6)? as usize);
    }
    let mut pos = str_off;
    let mut out = Vec::with_capacity(num_strings);
    for len in lengths {
        let end = pos
            .checked_add(len)
            .ok_or_else(|| err("METADATA_STRINGS string length overflow"))?;
        if end > blob.len() {
            return Err(err("METADATA_STRINGS string extends past end of blob"));
        }
        out.push(String::from_utf8_lossy(&blob[pos..end]).into_owned());
        pos = end;
    }
    Ok(out)
}

fn parse_metadata(
    block: &Block,
    nodes: &mut Vec<MdNode>,
    named: &mut HashMap<String, Vec<usize>>,
) -> Result<()> {
    let mut pending_name: Option<String> = None;

    for rec in block.records() {
        match rec.code {
            METADATA_STRINGS => {
                let num = *rec.ops.first().unwrap_or(&0) as usize;
                let off = *rec.ops.get(1).unwrap_or(&0) as usize;
                let blob = rec
                    .blob
                    .as_deref()
                    .ok_or_else(|| err("METADATA_STRINGS missing blob"))?;
                for s in decode_metadata_strings(num, off, blob)? {
                    nodes.push(MdNode::String(s));
                }
            }
            METADATA_STRING_OLD => {
                nodes.push(MdNode::String(ops_to_string(&rec.ops)));
            }
            METADATA_VALUE => {
                let ty_id = *rec.ops.first().unwrap_or(&0) as u32;
                let val_id = *rec.ops.get(1).unwrap_or(&0) as u32;
                nodes.push(MdNode::Value {
                    _ty_id: ty_id,
                    val_id,
                });
            }
            METADATA_NODE | METADATA_DISTINCT_NODE => {
                let refs: Vec<Option<usize>> = rec
                    .ops
                    .iter()
                    .map(|&v| if v == 0 { None } else { Some((v - 1) as usize) })
                    .collect();
                nodes.push(MdNode::Tuple(refs));
            }
            METADATA_NAME => {
                pending_name = Some(ops_to_string(&rec.ops));
            }
            METADATA_NAMED_NODE => {
                if let Some(name) = pending_name.take() {
                    let ids: Vec<usize> = rec.ops.iter().map(|&v| v as usize).collect();
                    named.insert(name, ids);
                }
            }
            // Index / offset records do not allocate a metadata ID.
            38 | 39 => {}
            _ => {
                // Other DI* records allocate an ID.
                nodes.push(MdNode::Other);
            }
        }
    }
    Ok(())
}

fn md_as_str(nodes: &[MdNode], idx: Option<usize>) -> Option<&str> {
    match nodes.get(idx?)? {
        MdNode::String(s) => Some(s.as_str()),
        _ => None,
    }
}

fn md_as_u32(nodes: &[MdNode], values: &[AirValue], idx: Option<usize>) -> Option<u32> {
    match nodes.get(idx?)? {
        MdNode::Value { val_id, .. } => match values.get(*val_id as usize)?.constant.as_ref()? {
            AirConstant::Null => Some(0),
            AirConstant::Int(v) => Some(*v as u32),
            _ => None,
        },
        _ => None,
    }
}

fn md_as_tuple(nodes: &[MdNode], idx: Option<usize>) -> Option<&[Option<usize>]> {
    match nodes.get(idx?)? {
        MdNode::Tuple(t) => Some(t.as_slice()),
        _ => None,
    }
}

fn resolve_rel(next_id: u32, encoded: u64, use_rel: bool) -> u32 {
    if use_rel {
        next_id.wrapping_sub(encoded as u32)
    } else {
        encoded as u32
    }
}

/// LLVM BitcodeReader.cpp::getValueTypePair: when the decoded value ID is a
/// forward reference (`>= next_id`), the record encodes its explicit type ID
/// immediately after the value ID.
fn decode_val_type_pair(
    ops: &[u64],
    oi: &mut usize,
    next_id: u32,
    use_rel: bool,
) -> Result<(u32, Option<u32>)> {
    if *oi >= ops.len() {
        return Err(err("missing value operand"));
    }
    let val_id = resolve_rel(next_id, ops[*oi], use_rel);
    *oi += 1;
    let explicit_ty = if val_id >= next_id {
        if *oi >= ops.len() {
            return Err(err("missing forward-reference type operand"));
        }
        let ty_id = ops[*oi] as u32;
        *oi += 1;
        Some(ty_id)
    } else {
        None
    };
    Ok((val_id, explicit_ty))
}

// LLVM BitCodeFormat, FUNC_CODE_INST_{INSERT,EXTRACT}VAL. Only the
// operands are value IDs. The remaining fields are literal aggregate indices.
fn aggregate_instruction(
    ops: &[u64], insert: bool, values: &[AirValue], use_rel: bool,
) -> Result<AirInstr> {
    let next = values.len() as u32;
    let mut ops = ops.iter().copied();
    let mut operand = || {
        let encoded = ops.next().ok_or_else(|| err("missing aggregate operand"))?;
        let id = resolve_rel(next, encoded, use_rel);
        let ty = &values.get(id as usize).ok_or_else(|| err("invalid aggregate operand"))?.ty;
        Ok((id, ty))
    };
    let (aggregate, aggregate_ty) = operand()?;
    let inserted = insert.then(operand).transpose()?;
    let mut ty = aggregate_ty;
    let mut indices = Vec::new();
    for index in ops {
        indices.push(u32::try_from(index).map_err(|_| err("invalid aggregate index"))?);
        ty = match ty {
            AirType::Struct { fields, .. } => fields.get(index as usize),
            AirType::Array { elem, len } if index < *len => Some(elem.as_ref()),
            _ => None,
        }.ok_or_else(|| err("invalid aggregate index"))?;
    }
    if indices.is_empty() {
        return Err(err("missing aggregate index"));
    }
    let (kind, result_ty) = if let Some((value, value_ty)) = inserted {
        if value_ty != ty {
            return Err(err("INSERTVAL field type mismatch"));
        }
        (AirInstrKind::InsertValue { aggregate, value, indices }, aggregate_ty)
    } else {
        (AirInstrKind::ExtractValue { aggregate, indices }, ty)
    };
    Ok(AirInstr { result_id: Some(next), result_ty: result_ty.clone(), kind })
}

// LLVM lib/Bitcode/Reader/BitcodeReader.cpp, classic FUNC_CODE_INST_SWITCH.
// Only the selector uses relative numbering. Case constants are absolute
// value IDs, even in AIR 2.8. Branch destinations are absolute block IDs.
fn switch_instruction(
    ops: &[u64],
    types: &[AirType],
    values: &[AirValue],
    use_rel: bool,
) -> Result<AirInstrKind> {
    let &[ty, cond, default, ref tail @ ..] = ops else {
        return Err(err("SWITCH missing selector or default"));
    };
    let (pairs, rest) = tail.as_chunks::<2>();
    if !rest.is_empty() {
        return Err(err("SWITCH incomplete case"));
    }
    let Some(ty @ AirType::Int(bits @ 1..=64)) = types.get(ty as usize) else {
        return Err(err("SWITCH requires a scalar integer type up to 64 bits"));
    };
    let block = |id| u32::try_from(id).map_err(|_| err("SWITCH block ID overflow"));
    let selector = resolve_rel(values.len() as u32, cond, use_rel);
    if cond > u32::MAX as u64 || values.get(selector as usize).map(|v| &v.ty) != Some(ty) {
        return Err(err("SWITCH invalid selector"));
    }
    let mask = u64::MAX >> (64 - bits);
    let mut cases = Vec::with_capacity(pairs.len());
    for &[id, dest] in pairs {
        let value = values.get(id as usize).filter(|v| &v.ty == ty);
        let key = match value.and_then(|v| v.constant.as_ref()) {
            Some(AirConstant::Null) => 0,
            Some(AirConstant::Int(n)) => *n as u64 & mask,
            _ => return Err(err("SWITCH expected a matching integer case constant")),
        };
        cases.push((key, block(dest)?));
    }
    Ok(AirInstrKind::Switch {
        selector,
        default: block(default)?,
        cases,
    })
}

fn parse_function_body(
    block: &Block,
    func: &FuncDecl,
    types: &[AirType],
    module_values: &[AirValue],
    use_rel: bool,
) -> Result<(Vec<AirBlock>, Vec<AirValue>)> {
    let mut values = module_values.to_vec();

    // Push function parameters into the value table right after module values.
    if let AirType::Function { params, .. } = &func.func_ty {
        for pty in params {
            values.push(AirValue::ssa(pty.clone()));
        }
    }

    // Parse any function-local CONSTANTS_BLOCK before instructions.
    for sub in block.subblocks() {
        if sub.id == CONSTANTS_BLOCK_ID {
            parse_constants(sub, types, &mut values)?;
        }
    }

    let mut blocks: Vec<AirBlock> = Vec::new();
    let mut cur_bb: usize = 0;

    for rec in block.records() {
        match rec.code {
            FUNC_CODE_DECLAREBLOCKS => {
                let n = *rec.ops.first().unwrap_or(&1) as usize;
                blocks = (0..n)
                    .map(|i| AirBlock {
                        id: i as u32,
                        instrs: Vec::new(),
                    })
                    .collect();
                cur_bb = 0;
            }
            _ => {
                if blocks.is_empty() {
                    blocks.push(AirBlock {
                        id: 0,
                        instrs: Vec::new(),
                    });
                }
                if cur_bb >= blocks.len() {
                    blocks.push(AirBlock {
                        id: cur_bb as u32,
                        instrs: Vec::new(),
                    });
                }

                let next_id = values.len() as u32;

                let instr = match rec.code {
                    FUNC_CODE_INST_BINOP => {
                        if rec.ops.len() < 3 {
                            return Err(err("BINOP record too short"));
                        }
                        let lhs = resolve_rel(next_id, rec.ops[0], use_rel);
                        let rhs = resolve_rel(next_id, rec.ops[1], use_rel);
                        let opcode = rec.ops[2] as u32;
                        let flags = *rec.ops.get(3).unwrap_or(&0) as u32;
                        let ty = values
                            .get(lhs as usize)
                            .map(|v| v.ty.clone())
                            .unwrap_or(AirType::Int(32));
                        values.push(AirValue::ssa(ty.clone()));
                        AirInstr {
                            result_id: Some(next_id),
                            result_ty: ty,
                            kind: AirInstrKind::BinOp {
                                opcode,
                                lhs,
                                rhs,
                                flags,
                            },
                        }
                    }
                    // LLVMBitCodes.h UnaryOpcodes defines only UNOP_FNEG (0).
                    // Both records inherit their operand type and define one SSA ID.
                    FUNC_CODE_INST_UNOP | FUNC_CODE_INST_FREEZE => {
                        let (&operand, rest) = rec
                            .ops
                            .split_first()
                            .ok_or_else(|| err("missing unary operand"))?;
                        let src = resolve_rel(next_id, operand, use_rel);
                        let ty = values
                            .get(src as usize)
                            .filter(|_| operand <= u32::MAX as u64)
                            .ok_or_else(|| err("invalid unary operand"))?
                            .ty
                            .clone();
                        let kind = match (rec.code, rest) {
                            (FUNC_CODE_INST_UNOP, [0] | [0, _]) if ty.is_float_or_float_vec() => {
                                let flags = u32::try_from(*rest.get(1).unwrap_or(&0))
                                    .map_err(|_| err("invalid FNEG flags"))?;
                                AirInstrKind::FNeg { src, flags }
                            }
                            (FUNC_CODE_INST_FREEZE, []) => AirInstrKind::Freeze { src },
                            _ => return Err(err("invalid or unsupported unary record")),
                        };
                        values.push(AirValue::ssa(ty.clone()));
                        AirInstr {
                            result_id: Some(next_id),
                            result_ty: ty,
                            kind,
                        }
                    }
                    FUNC_CODE_INST_CAST => {
                        if rec.ops.len() < 3 {
                            return Err(err("CAST record too short"));
                        }
                        let src = resolve_rel(next_id, rec.ops[0], use_rel);
                        let dest_ty = types
                            .get(rec.ops[1] as usize)
                            .cloned()
                            .unwrap_or(AirType::Opaque);
                        let opcode = rec.ops[2] as u32;
                        values.push(AirValue::ssa(dest_ty.clone()));
                        AirInstr {
                            result_id: Some(next_id),
                            result_ty: dest_ty,
                            kind: AirInstrKind::Cast { opcode, src },
                        }
                    }
                    FUNC_CODE_INST_GEP => {
                        if rec.ops.len() < 3 {
                            return Err(err("GEP record too short"));
                        }
                        let inbounds = rec.ops[0] != 0;
                        let src_elem_ty = types
                            .get(rec.ops[1] as usize)
                            .cloned()
                            .unwrap_or(AirType::Opaque);
                        let ptr = resolve_rel(next_id, rec.ops[2], use_rel);
                        let indices: Vec<u32> = rec
                            .ops
                            .iter()
                            .skip(3)
                            .map(|&op| resolve_rel(next_id, op, use_rel))
                            .collect();
                        let addr_space = match values.get(ptr as usize).map(|v| &v.ty) {
                            Some(AirType::Pointer { addr_space, .. }) => *addr_space,
                            _ => 1,
                        };
                        let mut cur_ty = &src_elem_ty;
                        for (pos, &idx_vid) in indices.iter().enumerate() {
                            if pos == 0 {
                                continue;
                            }
                            cur_ty = match cur_ty {
                                AirType::Struct { fields, .. } => {
                                    let field_idx = match values
                                        .get(idx_vid as usize)
                                        .and_then(|v| v.constant.as_ref())
                                    {
                                        Some(AirConstant::Null) => Some(0usize),
                                        Some(AirConstant::Int(n)) if *n >= 0 => {
                                            usize::try_from(*n).ok()
                                        }
                                        _ => None,
                                    };
                                    field_idx
                                        .and_then(|i| fields.get(i))
                                        .unwrap_or(&AirType::Opaque)
                                }
                                AirType::Array { elem, .. } | AirType::Vector { elem, .. } => {
                                    elem.as_ref()
                                }
                                _ => &AirType::Opaque,
                            };
                        }
                        let res_ty = AirType::Pointer {
                            pointee: Box::new(cur_ty.clone()),
                            addr_space,
                        };
                        values.push(AirValue::ssa(res_ty.clone()));
                        AirInstr {
                            result_id: Some(next_id),
                            result_ty: res_ty,
                            kind: AirInstrKind::Gep {
                                inbounds,
                                src_elem_ty,
                                ptr,
                                indices,
                            },
                        }
                    }
                    FUNC_CODE_INST_ALLOCA => {
                        let [ty_id, _, count, flags, addr_space @ ..] = rec.ops.as_slice() else {
                            return Err(err("ALLOCA record too short"));
                        };
                        // LLVMBitCodes.h AllocaPackedValues. The count ID is
                        // absolute, including in AIR's relative-ID functions.
                        let explicit_type = flags & (1 << 6) != 0;
                        let ty = types
                            .get(*ty_id as usize)
                            .ok_or_else(|| err("invalid ALLOCA type"))?;
                        let pointee = match (explicit_type, ty) {
                            (true, ty) => ty.clone(),
                            (false, AirType::Pointer { pointee, .. }) => pointee.as_ref().clone(),
                            _ => return Err(err("ALLOCA requires an allocated type")),
                        };
                        if flags & ((1 << 5) | (1 << 7)) != 0 || addr_space.len() > 1 {
                            return Err(err("unsupported ALLOCA flags"));
                        }
                        let encoded_align = (flags & 31) | ((flags >> 8) << 5);
                        let align = decode_alignment(encoded_align)?;
                        let res_ty = AirType::Pointer {
                            pointee: Box::new(pointee),
                            addr_space: addr_space.first().copied().unwrap_or(0) as u32,
                        };
                        values.push(AirValue::ssa(res_ty.clone()));
                        AirInstr {
                            result_id: Some(next_id),
                            result_ty: res_ty,
                            kind: AirInstrKind::Alloca {
                                count: *count as u32,
                                align,
                            },
                        }
                    }
                    FUNC_CODE_INST_LOAD => {
                        let mut oi = 0usize;
                        let (ptr, ptr_ty_id) =
                            decode_val_type_pair(&rec.ops, &mut oi, next_id, use_rel)?;
                        let rem = rec.ops.len().saturating_sub(oi);
                        if rem < 2 {
                            return Err(err("LOAD record too short"));
                        }
                        let res_ty = if rem > 2 {
                            let ty_id = rec.ops[oi] as usize;
                            oi += 1;
                            types.get(ty_id).cloned().unwrap_or(AirType::Opaque)
                        } else {
                            let ptr_ty = ptr_ty_id
                                .and_then(|tid| types.get(tid as usize))
                                .or_else(|| values.get(ptr as usize).map(|v| &v.ty));
                            match ptr_ty {
                                Some(AirType::Pointer { pointee, .. }) => (**pointee).clone(),
                                _ => AirType::Opaque,
                            }
                        };
                        let align_enc = rec.ops[oi];
                        let vol = rec.ops[oi + 1] != 0;
                        let align = decode_alignment(align_enc)?;
                        values.push(AirValue::ssa(res_ty.clone()));
                        AirInstr {
                            result_id: Some(next_id),
                            result_ty: res_ty,
                            kind: AirInstrKind::Load {
                                ptr,
                                align,
                                volatile: vol,
                            },
                        }
                    }
                    FUNC_CODE_INST_STORE => {
                        let mut oi = 0usize;
                        let (ptr, _) =
                            decode_val_type_pair(&rec.ops, &mut oi, next_id, use_rel)?;
                        let (val, _) =
                            decode_val_type_pair(&rec.ops, &mut oi, next_id, use_rel)?;
                        if oi + 2 > rec.ops.len() {
                            return Err(err("STORE record too short"));
                        }
                        let align_enc = rec.ops[oi];
                        let align = decode_alignment(align_enc)?;
                        let volatile = rec.ops[oi + 1] != 0;
                        AirInstr {
                            result_id: None,
                            result_ty: AirType::Void,
                            kind: AirInstrKind::Store {
                                ptr,
                                val,
                                align,
                                volatile,
                            },
                        }
                    }
                    FUNC_CODE_INST_CMP2 => {
                        if rec.ops.len() < 3 {
                            return Err(err("CMP2 record too short"));
                        }
                        let lhs = resolve_rel(next_id, rec.ops[0], use_rel);
                        let rhs = resolve_rel(next_id, rec.ops[1], use_rel);
                        let pred = rec.ops[2] as u32;
                        let res_ty = match values.get(lhs as usize).map(|v| &v.ty) {
                            Some(AirType::Vector { len, .. }) => AirType::Vector {
                                elem: Box::new(AirType::Int(1)),
                                len: *len,
                            },
                            _ => AirType::Int(1),
                        };
                        values.push(AirValue::ssa(res_ty.clone()));
                        let kind = if pred >= 32 {
                            AirInstrKind::ICmp { pred, lhs, rhs }
                        } else {
                            AirInstrKind::FCmp { pred, lhs, rhs }
                        };
                        AirInstr {
                            result_id: Some(next_id),
                            result_ty: res_ty,
                            kind,
                        }
                    }
                    FUNC_CODE_INST_BR => {
                        if rec.ops.len() == 1 {
                            AirInstr {
                                result_id: None,
                                result_ty: AirType::Void,
                                kind: AirInstrKind::Br {
                                    true_bb: rec.ops[0] as u32,
                                    false_bb: None,
                                    cond: None,
                                },
                            }
                        } else if rec.ops.len() >= 3 {
                            let cond = resolve_rel(next_id, rec.ops[2], use_rel);
                            AirInstr {
                                result_id: None,
                                result_ty: AirType::Void,
                                kind: AirInstrKind::Br {
                                    true_bb: rec.ops[0] as u32,
                                    false_bb: Some(rec.ops[1] as u32),
                                    cond: Some(cond),
                                },
                            }
                        } else {
                            return Err(err("BR record malformed"));
                        }
                    }
                    FUNC_CODE_INST_SWITCH => AirInstr {
                        result_id: None,
                        result_ty: AirType::Void,
                        kind: switch_instruction(&rec.ops, types, &values, use_rel)?,
                    },
                    FUNC_CODE_INST_UNREACHABLE => {
                        if !rec.ops.is_empty() {
                            return Err(err("UNREACHABLE takes no operands"));
                        }
                        AirInstr {
                            result_id: None,
                            result_ty: AirType::Void,
                            kind: AirInstrKind::Unreachable,
                        }
                    }
                    FUNC_CODE_INST_RET => {
                        let val = rec.ops.first().map(|&op| resolve_rel(next_id, op, use_rel));
                        AirInstr {
                            result_id: None,
                            result_ty: AirType::Void,
                            kind: AirInstrKind::Ret { val },
                        }
                    }
                    FUNC_CODE_INST_SELECT | FUNC_CODE_INST_VSELECT => {
                        if rec.ops.len() < 3 {
                            return Err(err("SELECT record too short"));
                        }
                        let true_val = resolve_rel(next_id, rec.ops[0], use_rel);
                        let false_val = resolve_rel(next_id, rec.ops[1], use_rel);
                        let cond = resolve_rel(next_id, rec.ops[2], use_rel);
                        let ty = values
                            .get(true_val as usize)
                            .map(|v| v.ty.clone())
                            .unwrap_or(AirType::Opaque);
                        values.push(AirValue::ssa(ty.clone()));
                        AirInstr {
                            result_id: Some(next_id),
                            result_ty: ty,
                            kind: AirInstrKind::Select {
                                cond,
                                true_val,
                                false_val,
                            },
                        }
                    }
                    FUNC_CODE_INST_PHI => {
                        if rec.ops.is_empty() {
                            return Err(err("PHI record empty"));
                        }
                        let ty = types
                            .get(rec.ops[0] as usize)
                            .cloned()
                            .unwrap_or(AirType::Opaque);
                        let mut incoming = Vec::new();
                        let mut idx = 1;
                        while idx + 1 < rec.ops.len() {
                            let val_id = if use_rel {
                                let delta = decode_signed_vbr(rec.ops[idx]);
                                (next_id as i64 - delta) as u32
                            } else {
                                rec.ops[idx] as u32
                            };
                            let bb_id = rec.ops[idx + 1] as u32;
                            incoming.push((val_id, bb_id));
                            idx += 2;
                        }
                        values.push(AirValue::ssa(ty.clone()));
                        AirInstr {
                            result_id: Some(next_id),
                            result_ty: ty,
                            kind: AirInstrKind::Phi { incoming },
                        }
                    }
                    FUNC_CODE_INST_EXTRACTVAL | FUNC_CODE_INST_INSERTVAL => {
                        let ins = aggregate_instruction(
                            &rec.ops, rec.code == FUNC_CODE_INST_INSERTVAL, &values, use_rel,
                        )?;
                        values.push(AirValue::ssa(ins.result_ty.clone()));
                        ins
                    }
                    FUNC_CODE_INST_EXTRACTELT => {
                        if rec.ops.len() < 2 {
                            return Err(err("EXTRACTELT record too short"));
                        }
                        let vec = resolve_rel(next_id, rec.ops[0], use_rel);
                        let idx = resolve_rel(next_id, rec.ops[1], use_rel);
                        let elem_ty = match values.get(vec as usize).map(|v| &v.ty) {
                            Some(AirType::Vector { elem, .. }) => (**elem).clone(),
                            _ => AirType::Int(32),
                        };
                        values.push(AirValue::ssa(elem_ty.clone()));
                        AirInstr {
                            result_id: Some(next_id),
                            result_ty: elem_ty,
                            kind: AirInstrKind::ExtractElement { vec, idx },
                        }
                    }
                    FUNC_CODE_INST_INSERTELT => {
                        if rec.ops.len() < 3 {
                            return Err(err("INSERTELT record too short"));
                        }
                        let vec = resolve_rel(next_id, rec.ops[0], use_rel);
                        let elt = resolve_rel(next_id, rec.ops[1], use_rel);
                        let idx = resolve_rel(next_id, rec.ops[2], use_rel);
                        let vec_ty = values
                            .get(vec as usize)
                            .map(|v| v.ty.clone())
                            .unwrap_or(AirType::Opaque);
                        values.push(AirValue::ssa(vec_ty.clone()));
                        AirInstr {
                            result_id: Some(next_id),
                            result_ty: vec_ty,
                            kind: AirInstrKind::InsertElement { vec, elt, idx },
                        }
                    }
                    FUNC_CODE_INST_SHUFFLEVEC => {
                        let mut oi = 0usize;
                        let (lhs, lhs_ty_id) =
                            decode_val_type_pair(&rec.ops, &mut oi, next_id, use_rel)?;
                        let (rhs, _) = decode_val_type_pair(&rec.ops, &mut oi, next_id, use_rel)?;
                        let (mask, mask_ty_id) =
                            decode_val_type_pair(&rec.ops, &mut oi, next_id, use_rel)?;
                        let lhs_ty = lhs_ty_id
                            .and_then(|tid| types.get(tid as usize))
                            .or_else(|| values.get(lhs as usize).map(|v| &v.ty));
                        let mask_ty = mask_ty_id
                            .and_then(|tid| types.get(tid as usize))
                            .or_else(|| values.get(mask as usize).map(|v| &v.ty));
                        let (Some(AirType::Vector { elem, .. }), Some(AirType::Vector { len, .. })) =
                            (lhs_ty, mask_ty)
                        else {
                            return Err(err("SHUFFLEVEC requires vector operands and mask"));
                        };
                        let ty = AirType::Vector {
                            elem: elem.clone(),
                            len: *len,
                        };
                        values.push(AirValue::ssa(ty.clone()));
                        AirInstr {
                            result_id: Some(next_id),
                            result_ty: ty,
                            kind: AirInstrKind::ShuffleVector { lhs, rhs, mask },
                        }
                    }
                    FUNC_CODE_INST_CALL => {
                        if rec.ops.len() < 3 {
                            return Err(err("CALL record too short"));
                        }
                        let ccinfo = rec.ops[1];
                        let mut op_idx = 2;
                        let mut flags = 0u32;
                        // Bit 17 (0x20000): CALL_FMF
                        if (ccinfo & (1 << 17)) != 0 {
                            flags = *rec.ops.get(op_idx).unwrap_or(&0) as u32;
                            op_idx += 1;
                        }
                        // Bit 15 (0x8000): CALL_EXPLICIT_TYPE
                        let explicit_fty = if (ccinfo & (1 << 15)) != 0 {
                            let fty_id = *rec.ops.get(op_idx).unwrap_or(&0) as usize;
                            op_idx += 1;
                            types.get(fty_id).cloned()
                        } else {
                            None
                        };
                        if op_idx >= rec.ops.len() {
                            return Err(err("CALL missing callee operand"));
                        }
                        let callee_val_id = resolve_rel(next_id, rec.ops[op_idx], use_rel);
                        op_idx += 1;
                        let args: Vec<u32> = rec.ops[op_idx..]
                            .iter()
                            .map(|&op| resolve_rel(next_id, op, use_rel))
                            .collect();

                        let callee_val = values.get(callee_val_id as usize);
                        let callee_name = callee_val
                            .and_then(|v| v.func_name.clone().or_else(|| v.name.clone()))
                            .unwrap_or_else(|| format!("fn_{}", callee_val_id));

                        let ret_ty = explicit_fty
                            .or_else(|| {
                                callee_val.and_then(|v| match &v.ty {
                                    AirType::Pointer { pointee, .. } => Some((**pointee).clone()),
                                    AirType::Function { .. } => Some(v.ty.clone()),
                                    _ => None,
                                })
                            })
                            .and_then(|t| match t {
                                AirType::Function { ret, .. } => Some(*ret),
                                _ => None,
                            })
                            .unwrap_or(AirType::Void);

                        let result_id = if ret_ty == AirType::Void {
                            None
                        } else {
                            values.push(AirValue::ssa(ret_ty.clone()));
                            Some(next_id)
                        };

                        AirInstr {
                            result_id,
                            result_ty: ret_ty,
                            kind: AirInstrKind::Call {
                                callee_name,
                                args,
                                flags,
                            },
                        }
                    }
                    other => AirInstr {
                        result_id: None,
                        result_ty: AirType::Void,
                        kind: AirInstrKind::Unknown {
                            record_code: other,
                            ops: rec.ops.clone(),
                        },
                    },
                };

                let is_terminator = instr.kind.is_terminator();
                blocks[cur_bb].instrs.push(instr);
                if is_terminator {
                    cur_bb += 1;
                }
            }
        }
    }

    // Apply function VALUE_SYMTAB names if present.
    for sub in block.subblocks() {
        if sub.id == VALUE_SYMTAB_BLOCK_ID {
            for rec in sub.records() {
                if rec.code == VST_CODE_ENTRY && rec.ops.len() >= 2 {
                    let val_id = rec.ops[0] as usize;
                    let name = ops_to_string(&rec.ops[1..]);
                    if let Some(v) = values.get_mut(val_id) {
                        v.name = Some(name);
                    }
                }
            }
        }
    }

    Ok((blocks, values))
}

// Shared by the IR decoder and reflection. Keep the raw metadata graph until
// each consumer has decoded the information it needs.
pub(crate) struct ModuleRecords<'a> {
    version: u32,
    target_triple: String,
    data_layout: String,
    types: Vec<AirType>,
    func_blocks: Vec<&'a Block>,
    pub(crate) module_values: Vec<AirValue>,
    pub(crate) func_decls: Vec<FuncDecl>,
    pub(crate) md_nodes: Vec<MdNode>,
    pub(crate) named_md: HashMap<String, Vec<usize>>,
}

pub(crate) fn parse_module_records(top_blocks: &[Block]) -> Result<ModuleRecords<'_>> {
    // First extract top-level STRTAB_BLOCK (id=23) if present (LLVM >= 5 / AIR 2.x).
    let mut strtab: Vec<u8> = Vec::new();
    for b in top_blocks {
        if b.id == STRTAB_BLOCK_ID {
            for rec in b.records() {
                if rec.code == 1 {
                    if let Some(blob) = &rec.blob {
                        strtab = blob.clone();
                    }
                }
            }
        }
    }

    let module_block = top_blocks
        .iter()
        .find(|b| b.id == MODULE_BLOCK_ID)
        .ok_or_else(|| err("bitstream contains no MODULE_BLOCK"))?;

    let mut version: u32 = 0;
    let mut target_triple = String::new();
    let mut data_layout = String::new();
    let mut types: Vec<AirType> = Vec::new();
    let mut module_values: Vec<AirValue> = Vec::new();
    let mut func_decls: Vec<FuncDecl> = Vec::new();
    let mut md_nodes: Vec<MdNode> = Vec::new();
    let mut named_md: HashMap<String, Vec<usize>> = HashMap::new();
    let mut func_blocks: Vec<&Block> = Vec::new();

    // Pass 1: parse module version, triple, datalayout, and TYPE_BLOCK_ID_NEW.
    for rec in module_block.records() {
        match rec.code {
            MODULE_CODE_VERSION => {
                version = *rec.ops.first().unwrap_or(&0) as u32;
            }
            MODULE_CODE_TRIPLE => {
                target_triple = ops_to_string(&rec.ops);
            }
            MODULE_CODE_DATALAYOUT => {
                data_layout = ops_to_string(&rec.ops);
            }
            _ => {}
        }
    }

    for sub in module_block.subblocks() {
        if sub.id == TYPE_BLOCK_ID_NEW {
            types = parse_types(sub)?;
        }
    }

    // Pass 2: collect module-level global values (GLOBALVAR, FUNCTION) in record order.
    let use_strtab = version >= 2 && !strtab.is_empty();
    for rec in module_block.records() {
        match rec.code {
            MODULE_CODE_GLOBALVAR => {
                let (name, ops) = if use_strtab && rec.ops.len() >= 2 {
                    let off = rec.ops[0] as usize;
                    let len = rec.ops[1] as usize;
                    let s = if off + len <= strtab.len() {
                        String::from_utf8_lossy(&strtab[off..off + len]).into_owned()
                    } else {
                        String::new()
                    };
                    (s, &rec.ops[2..])
                } else {
                    (String::new(), rec.ops.as_slice())
                };
                let [ty_id, flags, init, _, align, ..] = ops else {
                    return Err(err("GLOBALVAR record too short"));
                };
                let mut ty = types
                    .get(*ty_id as usize)
                    .cloned()
                    .unwrap_or(AirType::Opaque);
                // LLVM BitcodeReader.cpp: when bit 1 is set, the record gives
                // the pointee type and packs the address space above that bit.
                if flags & 2 != 0 {
                    ty = AirType::Pointer {
                        pointee: Box::new(ty),
                        addr_space: (flags >> 2) as u32,
                    };
                }
                module_values.push(AirValue {
                    ty,
                    constant: None,
                    name: if name.is_empty() { None } else { Some(name) },
                    func_name: None,
                    global: Some(AirGlobal {
                        align: decode_alignment(*align)?,
                        initializer: (*init as u32).checked_sub(1),
                    }),
                });
            }
            MODULE_CODE_FUNCTION => {
                let (name, fty_idx, is_proto) = if use_strtab && rec.ops.len() >= 5 {
                    let off = rec.ops[0] as usize;
                    let len = rec.ops[1] as usize;
                    let s = if off + len <= strtab.len() {
                        String::from_utf8_lossy(&strtab[off..off + len]).into_owned()
                    } else {
                        String::new()
                    };
                    (s, rec.ops[2] as usize, rec.ops[4] != 0)
                } else if rec.ops.len() >= 3 {
                    (String::new(), rec.ops[0] as usize, rec.ops[2] != 0)
                } else {
                    continue;
                };
                let func_ty = types.get(fty_idx).cloned().unwrap_or(AirType::Opaque);
                let val_id = module_values.len() as u32;
                let ptr_ty = AirType::Pointer {
                    pointee: Box::new(func_ty.clone()),
                    addr_space: 0,
                };
                module_values.push(AirValue {
                    ty: ptr_ty,
                    constant: None,
                    name: if name.is_empty() {
                        None
                    } else {
                        Some(name.clone())
                    },
                    func_name: if name.is_empty() {
                        None
                    } else {
                        Some(name.clone())
                    },
                    global: None,
                });
                func_decls.push(FuncDecl {
                    name,
                    value_id: val_id,
                    func_ty,
                    is_proto,
                });
            }
            _ => {}
        }
    }

    // Pass 3: parse module-level CONSTANTS_BLOCK, METADATA_BLOCK, VALUE_SYMTAB, and collect FUNCTION_BLOCKs.
    for sub in module_block.subblocks() {
        match sub.id {
            CONSTANTS_BLOCK_ID => {
                parse_constants(sub, &types, &mut module_values)?;
            }
            METADATA_BLOCK_ID => {
                parse_metadata(sub, &mut md_nodes, &mut named_md)?;
            }
            FUNCTION_BLOCK_ID => {
                func_blocks.push(sub);
            }
            VALUE_SYMTAB_BLOCK_ID => {
                // In version < 2, function names live in VALUE_SYMTAB.
                for rec in sub.records() {
                    if (rec.code == VST_CODE_ENTRY || rec.code == VST_CODE_FNENTRY)
                        && rec.ops.len() >= 2
                    {
                        let val_id = rec.ops[0] as usize;
                        let name_ops = if rec.code == VST_CODE_FNENTRY && rec.ops.len() >= 3 {
                            &rec.ops[2..]
                        } else {
                            &rec.ops[1..]
                        };
                        let name = ops_to_string(name_ops);
                        if !name.is_empty() {
                            if let Some(v) = module_values.get_mut(val_id) {
                                if v.name.is_none() {
                                    v.name = Some(name.clone());
                                }
                                if v.func_name.is_none() {
                                    v.func_name = Some(name.clone());
                                }
                            }
                            for fd in &mut func_decls {
                                if fd.value_id as usize == val_id && fd.name.is_empty() {
                                    fd.name = name.clone();
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    Ok(ModuleRecords {
        version,
        target_triple,
        data_layout,
        types,
        func_blocks,
        module_values,
        func_decls,
        md_nodes,
        named_md,
    })
}

// Decode a non-entry function only when a lowering pass needs its body.
// Function parameters start immediately after the module values.
#[cfg(any(test, feature = "mesa"))]
pub(crate) fn helper_body(data: &[u8], name: &str) -> Result<(u32, Vec<AirBlock>, Vec<AirValue>)> {
    let top = parse_bitstream(data)?;
    let module = parse_module_records(&top)?;
    let (decl, block) = module
        .func_decls
        .iter()
        .filter(|f| !f.is_proto)
        .zip(module.func_blocks)
        .find(|(f, _)| f.name == name)
        .ok_or_else(|| err("missing AIR helper definition"))?;
    let (blocks, values) = parse_function_body(
        block,
        decl,
        &module.types,
        &module.module_values,
        module.version >= 1,
    )?;
    Ok((module.module_values.len() as u32, blocks, values))
}

/// Decoded non-prototype function in an AIR bitcode module (entry points,
/// internal helpers, global constructors, or linked visible functions).
#[derive(Debug, Clone)]
pub struct AirDefinedFunction {
    pub name: String,
    pub ret_ty: AirType,
    pub param_tys: Vec<AirType>,
    pub first_arg_val_id: u32,
    pub blocks: Vec<AirBlock>,
    pub values: Vec<AirValue>,
}

/// Parse every defined (non-prototype) function in an AIR bitcode buffer.
pub fn parse_defined_functions(data: &[u8]) -> Result<Vec<AirDefinedFunction>> {
    let top = parse_bitstream(data)?;
    let module = parse_module_records(&top)?;
    let use_rel = module.version >= 1;
    let first_arg_val_id = module.module_values.len() as u32;
    let mut out = Vec::new();
    for (decl, block) in module
        .func_decls
        .iter()
        .filter(|f| !f.is_proto)
        .zip(module.func_blocks)
    {
        let (blocks, values) =
            parse_function_body(block, decl, &module.types, &module.module_values, use_rel)?;
        let (ret_ty, param_tys) = match &decl.func_ty {
            AirType::Function { ret, params, .. } => ((**ret).clone(), params.clone()),
            _ => (AirType::Void, Vec::new()),
        };
        out.push(AirDefinedFunction {
            name: decl.name.clone(),
            ret_ty,
            param_tys,
            first_arg_val_id,
            blocks,
            values,
        });
    }
    Ok(out)
}

/// Parse an Apple AIR bitcode buffer (either `0x0B17C0DE`-wrapped or raw `BC\xC0\xDE`)
/// into a decoded `AirModule`.
pub fn parse_air_module(data: &[u8]) -> Result<AirModule> {
    let top_blocks = parse_bitstream(data)?;

    let ModuleRecords {
        version,
        target_triple,
        data_layout,
        types,
        func_blocks,
        module_values,
        func_decls,
        md_nodes,
        named_md,
    } = parse_module_records(&top_blocks)?;

    // Extract !air.version = !{!{maj, min, pat}}
    let air_version = named_md
        .get("air.version")
        .and_then(|ids| ids.first().copied())
        .and_then(|id| md_as_tuple(&md_nodes, Some(id)))
        .and_then(|t| {
            let maj = md_as_u32(&md_nodes, &module_values, *t.first()?)?;
            let min = md_as_u32(&md_nodes, &module_values, *t.get(1)?)?;
            let pat = md_as_u32(&md_nodes, &module_values, *t.get(2)?)?;
            Some((maj, min, pat))
        });

    // Map defined (non-proto) functions to their FUNCTION_BLOCKs in order.
    let defined_funcs: Vec<&FuncDecl> = func_decls.iter().filter(|f| !f.is_proto).collect();
    let mut func_body_by_val_id: HashMap<u32, (&FuncDecl, &Block)> = HashMap::new();
    for (fd, fb) in defined_funcs.iter().zip(func_blocks.iter()) {
        func_body_by_val_id.insert(fd.value_id, (*fd, *fb));
    }

    let use_rel = version >= 1;
    let mut kernels = Vec::new();

    // AIR 2.8 entry schemas measured in docs/METAL-3D-DESIGN.md and MSL 3.0-3.2
    // mesh/object probes. Keep the stage explicit so stages never collide.
    for (metadata_name, stage) in [
        ("air.kernel", 0),
        ("air.vertex", 1),
        ("air.fragment", 2),
        ("air.mesh", 3),
        ("air.object", 4),
    ] {
        if let Some(kernel_md_ids) = named_md.get(metadata_name) {
            for &kmd_id in kernel_md_ids {
                let Some(ktuple) = md_as_tuple(&md_nodes, Some(kmd_id)) else {
                    continue;
                };
                let func_val_id = match ktuple
                    .first()
                    .and_then(|&o| o)
                    .and_then(|i| md_nodes.get(i))
                {
                    Some(MdNode::Value { val_id, .. }) => *val_id,
                    _ => continue,
                };
                let Some(&(fd, fb)) = func_body_by_val_id.get(&func_val_id) else {
                    continue;
                };

                let (blocks, values) =
                    parse_function_body(fb, fd, &types, &module_values, use_rel)?;
                let first_arg_val_id = module_values.len() as u32;
                let param_types: &[AirType] = match &fd.func_ty {
                    AirType::Function { params, .. } => params.as_slice(),
                    _ => &[],
                };

                let mut args = Vec::new();
                let mut output_kind = 0;
                let mut mesh_info = if matches!(stage, 3 | 4) {
                    Some(AirMeshMetadata::default())
                } else {
                    None
                };
                if let Some(outputs) = ktuple.get(1).and_then(|&o| md_as_tuple(&md_nodes, o)) {
                    if outputs.len() == 1 {
                        if let Some(output) = md_as_tuple(&md_nodes, outputs[0]) {
                            match output.first().and_then(|&o| md_as_str(&md_nodes, o)) {
                                Some("air.position") if stage == 1 => output_kind = 1,
                                Some("air.render_target")
                                    if stage == 2
                                        && output.get(1).and_then(|&o| {
                                            md_as_u32(&md_nodes, &module_values, o)
                                        }) == Some(0) =>
                                {
                                    output_kind = 2
                                }
                                _ => {}
                            }
                        }
                    }
                }
                if let Some(arg_list) = ktuple.get(2).and_then(|&o| md_as_tuple(&md_nodes, o)) {
                    for &arg_md_opt in arg_list {
                        let Some(arg_tuple) = md_as_tuple(&md_nodes, arg_md_opt) else {
                            continue;
                        };
                        let arg_index = md_as_u32(
                            &md_nodes,
                            &module_values,
                            arg_tuple.first().copied().flatten(),
                        )
                        .unwrap_or(args.len() as u32);
                        let mut kind = AirArgKind::Unknown;
                        let mut buffer_index = 0u32;
                        let mut address_space = 0u32;
                        let mut access = AirAccess::Unknown;
                        let mut type_size = 0u32;
                        let mut type_align = 0u32;
                        let mut arg_name = String::new();
                        let mut type_name = String::new();

                        let mut i = 1;
                        while i < arg_tuple.len() {
                            if let Some(tag) = md_as_str(&md_nodes, arg_tuple[i]) {
                                match tag {
                                    "air.buffer" => kind = AirArgKind::Buffer,
                                    "air.texture" => kind = AirArgKind::Texture,
                                    "air.sampler" => kind = AirArgKind::Sampler,
                                    // Fragment argument metadata measured in docs/METAL-3D-DESIGN.md §1.4.
                                    "air.position" if stage == 2 => {
                                        kind = AirArgKind::FragmentPosition
                                    }
                                    "air.vertex_id" => kind = AirArgKind::VertexId,
                                    "air.instance_id" => kind = AirArgKind::InstanceId,
                                    "air.thread_position_in_grid" => {
                                        kind = AirArgKind::ThreadPositionInGrid
                                    }
                                    "air.thread_position_in_threadgroup" => {
                                        kind = AirArgKind::ThreadPositionInThreadgroup
                                    }
                                    "air.threadgroup_position_in_grid" => {
                                        kind = AirArgKind::ThreadgroupPositionInGrid
                                    }
                                    "air.threads_per_threadgroup" => {
                                        kind = AirArgKind::ThreadsPerThreadgroup
                                    }
                                    "air.thread_index_in_threadgroup" => {
                                        kind = AirArgKind::ThreadIndexInThreadgroup
                                    }
                                    "air.thread_index_in_simdgroup" => {
                                        kind = AirArgKind::ThreadIndexInSimdgroup
                                    }
                                    "air.simdgroups_per_threadgroup" => {
                                        kind = AirArgKind::SimdgroupsPerThreadgroup
                                    }
                                    "air.simdgroup_index_in_threadgroup" => {
                                        kind = AirArgKind::SimdgroupIndexInThreadgroup
                                    }
                                    "air.threads_per_simdgroup" => {
                                        kind = AirArgKind::ThreadsPerSimdgroup
                                    }
                                    "air.thread_index_in_quadgroup" => {
                                        kind = AirArgKind::ThreadIndexInQuadgroup
                                    }
                                    "air.quadgroups_per_threadgroup" => {
                                        kind = AirArgKind::QuadgroupsPerThreadgroup
                                    }
                                    "air.quadgroup_index_in_threadgroup" => {
                                        kind = AirArgKind::QuadgroupIndexInThreadgroup
                                    }
                                    "air.threads_per_quadgroup" => {
                                        kind = AirArgKind::ThreadsPerQuadgroup
                                    }
                                    "air.payload" => {
                                        kind = AirArgKind::ObjectPayload;
                                        if address_space == 0 {
                                            address_space = 6;
                                        }
                                    }
                                    "air.mesh_grid_properties" => {
                                        kind = AirArgKind::MeshGridProperties
                                    }
                                    "air.mesh" => {
                                        kind = AirArgKind::Mesh;
                                        if let Some(mt) = md_as_tuple(
                                            &md_nodes,
                                            arg_tuple.get(i + 1).copied().flatten(),
                                        ) {
                                            if mt.len() >= 6
                                                && md_as_str(&md_nodes, mt[0])
                                                    == Some("air.mesh_type_info")
                                            {
                                                let mi = mesh_info
                                                    .get_or_insert_with(AirMeshMetadata::default);
                                                mi.max_vertices =
                                                    md_as_u32(&md_nodes, &module_values, mt[3])
                                                        .unwrap_or(mi.max_vertices);
                                                mi.max_primitives =
                                                    md_as_u32(&md_nodes, &module_values, mt[4])
                                                        .unwrap_or(mi.max_primitives);
                                                mi.topology = match md_as_str(&md_nodes, mt[5]) {
                                                    Some("air.point") => AirMeshTopology::Point,
                                                    Some("air.line") => AirMeshTopology::Line,
                                                    _ => AirMeshTopology::Triangle,
                                                };
                                                i += 1;
                                            }
                                        }
                                    }
                                    "air.location_index" => {
                                        if let Some(v) = md_as_u32(
                                            &md_nodes,
                                            &module_values,
                                            arg_tuple.get(i + 1).copied().flatten(),
                                        ) {
                                            buffer_index = v;
                                            i += 1;
                                        }
                                    }
                                    "air.address_space" => {
                                        if let Some(v) = md_as_u32(
                                            &md_nodes,
                                            &module_values,
                                            arg_tuple.get(i + 1).copied().flatten(),
                                        ) {
                                            address_space = v;
                                            i += 1;
                                        }
                                    }
                                    "air.read" => access = AirAccess::Read,
                                    "air.write" => access = AirAccess::Write,
                                    "air.read_write" => access = AirAccess::ReadWrite,
                                    "air.arg_type_size" => {
                                        if let Some(v) = md_as_u32(
                                            &md_nodes,
                                            &module_values,
                                            arg_tuple.get(i + 1).copied().flatten(),
                                        ) {
                                            type_size = v;
                                            i += 1;
                                        }
                                    }
                                    "air.arg_type_align_size" => {
                                        if let Some(v) = md_as_u32(
                                            &md_nodes,
                                            &module_values,
                                            arg_tuple.get(i + 1).copied().flatten(),
                                        ) {
                                            type_align = v;
                                            i += 1;
                                        }
                                    }
                                    "air.arg_type_name" => {
                                        if let Some(s) = md_as_str(
                                            &md_nodes,
                                            arg_tuple.get(i + 1).copied().flatten(),
                                        ) {
                                            type_name = s.to_string();
                                            i += 1;
                                        }
                                    }
                                    "air.arg_name" => {
                                        if let Some(s) = md_as_str(
                                            &md_nodes,
                                            arg_tuple.get(i + 1).copied().flatten(),
                                        ) {
                                            arg_name = s.to_string();
                                            i += 1;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            i += 1;
                        }

                        let ty = param_types
                            .get(arg_index as usize)
                            .cloned()
                            .unwrap_or(AirType::Opaque);
                        if kind == AirArgKind::ObjectPayload {
                            let mi = mesh_info.get_or_insert_with(AirMeshMetadata::default);
                            if type_size != 0 {
                                mi.payload_size = type_size;
                            }
                            if type_align != 0 {
                                mi.payload_align = type_align;
                            }
                        }
                        args.push(AirArg {
                            arg_index,
                            value_id: first_arg_val_id + arg_index,
                            kind,
                            buffer_index,
                            address_space,
                            access,
                            type_size,
                            type_align,
                            ty,
                            name: arg_name,
                            type_name,
                        });
                    }
                }
                for &extra in ktuple.iter().skip(3) {
                    if let Some(et) = md_as_tuple(&md_nodes, extra) {
                        match et.first().and_then(|&o| md_as_str(&md_nodes, o)) {
                            Some("air.max_vertex_count") => {
                                if let Some(v) = md_as_u32(
                                    &md_nodes,
                                    &module_values,
                                    et.get(1).copied().flatten(),
                                ) {
                                    mesh_info
                                        .get_or_insert_with(AirMeshMetadata::default)
                                        .max_vertices = v;
                                }
                            }
                            Some("air.max_primitive_count") => {
                                if let Some(v) = md_as_u32(
                                    &md_nodes,
                                    &module_values,
                                    et.get(1).copied().flatten(),
                                ) {
                                    mesh_info
                                        .get_or_insert_with(AirMeshMetadata::default)
                                        .max_primitives = v;
                                }
                            }
                            _ => {}
                        }
                    }
                }

                kernels.push(AirKernel {
                    name: fd.name.clone(),
                    stage,
                    output_kind,
                    func_value_id: func_val_id,
                    args,
                    blocks,
                    values,
                    mesh_info,
                });
            }
        }
    }

    Ok(AirModule {
        target_triple,
        data_layout,
        air_version,
        kernels,
    })
}

#[cfg(test)]
mod aggregate_tests {
    use super::*;

    #[test]
    fn nested_insert_then_extract_uses_one_id_each() {
        let ty = AirType::Struct {
            fields: vec![AirType::Array { elem: Box::new(AirType::Float), len: 2 }],
            name: None, packed: false,
        };
        let mut values = vec![AirValue::ssa(ty.clone()), AirValue::ssa(AirType::Float)];
        let ins = aggregate_instruction(&[2, 1, 0, 1], true, &values, true).unwrap();
        assert_eq!(ins.result_id, Some(2));
        assert_eq!(ins.result_ty, ty);
        assert!(matches!(ins.kind, AirInstrKind::InsertValue { aggregate: 0, value: 1, .. }));
        values.push(AirValue::ssa(ins.result_ty));
        let extract = aggregate_instruction(&[1, 0, 1], false, &values, true).unwrap();
        assert_eq!(extract.result_id, Some(3));
        assert_eq!(extract.result_ty, AirType::Float);
        assert!(matches!(extract.kind, AirInstrKind::ExtractValue { aggregate: 2, .. }));
        for ops in [&[0,1][..], &[0,1,0,2], &[0,0,0,1], &[0,1,1], &[0,1,u64::MAX]] {
            assert!(aggregate_instruction(ops, true, &values, false).is_err());
        }
    }

    #[test]
    fn captured_aggregate_returns_if_present() {
        let root = std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
            .join("nvd-build/air-3d-probe");
        for (name, last, fields) in [("vs_main",49,3), ("vs_vid",30,2), ("fs_user",35,2), ("fs_mrt_depth",27,2)] {
            let Ok(bytes) = std::fs::read(root.join(format!("{name}.air"))) else {continue};
            let module = parse_air_module(&bytes).unwrap();
            let k = &module.kernels[0];
            let metadata = crate::metadata::parse_air_metadata(&bytes).unwrap();
            assert_eq!(metadata.for_kernel(k).unwrap().outputs.len(), fields);
            let (ret, body) = k.blocks[0].instrs.split_last().unwrap();
            assert!(matches!(ret.kind, AirInstrKind::Ret { val: Some(id) } if id == last));
            assert_eq!(k.values.len(), last as usize + 1);
            for (i, ins) in body[body.len()-fields..].iter().enumerate() {
                let id = last + 1 - (fields-i) as u32;
                assert_eq!(ins.result_id, Some(id));
                assert!(matches!(&ins.kind, AirInstrKind::InsertValue { aggregate, indices, .. }
                    if (i == 0 || *aggregate == id-1) && indices == &[i as u32]));
            }
        }
    }
}

#[cfg(test)]
mod control_flow_tests {
    use super::*;
    use crate::bitstream::{BlockItem, Record};
    use crate::cfg::{Cfg, Fallback};

    fn record(code: u32, ops: &[u64]) -> BlockItem {
        BlockItem::Record(Record {
            code,
            ops: ops.to_vec(),
            blob: None,
        })
    }

    fn constant(c: AirConstant) -> AirValue {
        AirValue {
            constant: Some(c),
            ..AirValue::ssa(AirType::Int(8))
        }
    }

    #[test]
    fn switch_splits_blocks_and_preserves_phi_numbering() {
        let values = [
            constant(AirConstant::Null),
            constant(AirConstant::Int(-1)),
            AirValue::ssa(AirType::Int(8)),
            AirValue::ssa(AirType::Float),
        ];
        let func = FuncDecl {
            name: "test".into(),
            value_id: 0,
            func_ty: AirType::Function {
                ret: Box::new(AirType::Float),
                params: vec![],
                vararg: false,
            },
            is_proto: false,
        };
        let block = Block {
            id: FUNCTION_BLOCK_ID,
            items: vec![
                record(1, &[4]),
                record(58, &[2]),                   // %4 = freeze %2
                record(12, &[0, 1, 1, 0, 2, 1, 2]), // both cases go to bb2
                record(15, &[]),
                record(16, &[1, 4, 0, 4, 0]), // %5 = phi [%3, bb0] twice
                record(56, &[1, 0, 254]),     // %6 = fneg %5
                record(11, &[3]),
                record(10, &[1]),
            ],
        };
        let types = [AirType::Int(8), AirType::Float];
        let (blocks, values) = parse_function_body(&block, &func, &types, &values, true).unwrap();
        assert_eq!(values.len(), 7);
        assert!(matches!(
            blocks[0].instrs[0].kind,
            AirInstrKind::Freeze { src: 2 }
        ));
        assert!(matches!(&blocks[0].instrs[1].kind,
            AirInstrKind::Switch { selector: 4, default: 1, cases } if cases == &[(0, 2), (255, 2)]));
        assert!(matches!(
            blocks[1].instrs[0].kind,
            AirInstrKind::Unreachable
        ));
        assert!(matches!(
            blocks[2].instrs[1].kind,
            AirInstrKind::FNeg { src: 5, flags: 254 }
        ));
        assert!(matches!(
            blocks[3].instrs[0].kind,
            AirInstrKind::Ret { val: Some(6) }
        ));
        let cfg = Cfg::from_air(&blocks).unwrap();
        assert_eq!(cfg.successors(0), &[1, 2]);
        assert_eq!(cfg.predecessors(2), &[0]);
        assert_eq!(cfg.structurize().fallback, Some(Fallback::Switch));
    }

    #[test]
    fn absolute_switch_and_malformed_cases() {
        let values = [
            AirValue::ssa(AirType::Int(8)),
            constant(AirConstant::Undef),
            AirValue::ssa(AirType::Float),
        ];
        let parse = |ops: &[u64]| switch_instruction(ops, &[AirType::Int(8)], &values, false);
        assert!(matches!(parse(&[0, 0, 1]).unwrap(),
            AirInstrKind::Switch { selector: 0, default: 1, cases } if cases.is_empty()));
        for ops in [
            &[0, 0][..],
            &[0, 0, 1, 1],
            &[0, 0, 1, 0, 2],
            &[0, 0, 1, 1, 2],
            &[0, 0, 1, 99, 2],
            &[0, 2, 1],
            &[0, 0, u64::MAX],
            &[1, 0, 1],
        ] {
            assert!(parse(ops).is_err(), "{ops:?}");
        }
    }

    #[test]
    fn forward_ref_store_and_bfloat_type_parse() {
        let mut oi = 0usize;
        let ops = [1u64, u32::MAX as u64 - 3, 1, 7, 0];
        let (ptr, ptr_ty) = decode_val_type_pair(&ops, &mut oi, 10, true).unwrap();
        assert_eq!((ptr, ptr_ty, oi), (9, None, 1));
        let (val, val_ty) = decode_val_type_pair(&ops, &mut oi, 10, true).unwrap();
        assert_eq!((val, val_ty, oi), (14, Some(1), 3));
        assert_eq!(decode_alignment(ops[oi]).unwrap(), 64);

        let type_block = Block {
            id: TYPE_BLOCK_ID_NEW,
            items: vec![record(TYPE_CODE_BFLOAT, &[])],
        };
        let tys = parse_types(&type_block).unwrap();
        assert_eq!(tys, vec![AirType::BFloat]);
    }
}
