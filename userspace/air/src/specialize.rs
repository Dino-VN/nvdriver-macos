// SPDX-License-Identifier: MIT
//
// Compile-time AIR specialization: function-constant & _GLOBAL__sub_I_*
// evaluation, module-internal & linked visible function inlining, static-alloca
// store-to-load forwarding (SROA), constant branch/switch folding, and dead
// block pruning.

#![forbid(unsafe_code)]

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use crate::ir::{AirBlock, AirConstant, AirInstr, AirInstrKind as Op, AirKernel, AirType, AirValue};
use crate::metadata::{parse_air_metadata, FunctionConstant};
use crate::parser::{parse_defined_functions, AirDefinedFunction};
use crate::provenance::{field_prefix, layout};

/// Caller-supplied Metal `[[function_constant(index)]]` specialization value.
#[derive(Debug, Clone, Copy)]
pub struct FunctionConstantValue<'a> {
    pub index: u32,
    pub data: &'a [u8],
}

/// Caller-supplied linked / visible function module (`MTLComputePipelineDescriptor.linkedFunctions`).
#[derive(Debug, Clone, Copy)]
pub struct LinkedFunction<'a> {
    /// Visible name referenced by callers (without `.MTL_VISIBLE_FN_REF` suffix).
    /// If empty, matches by the defined function name inside `bitcode`.
    pub name: &'a str,
    /// Optional symbol inside `bitcode` to bind under `name` (defaults to `name`).
    pub symbol: Option<&'a str>,
    pub bitcode: &'a [u8],
    pub function_constants: &'a [FunctionConstantValue<'a>],
}

#[derive(Debug, Clone)]
struct CtorVal {
    elem_bits: u32,
    lanes: Vec<u64>,
}

impl CtorVal {
    fn scalar(bits: u32, v: u64) -> Self {
        Self {
            elem_bits: bits,
            lanes: vec![mask_bits(v, bits)],
        }
    }

    fn zero_for(ty: &AirType) -> Option<Self> {
        let (bits, count) = scalar_or_vec_shape(ty)?;
        Some(Self {
            elem_bits: bits,
            lanes: vec![0; count as usize],
        })
    }

    fn from_constant(ty: &AirType, c: &AirConstant, values: &[AirValue]) -> Option<Self> {
        let (bits, count) = scalar_or_vec_shape(ty)?;
        match c {
            AirConstant::Null | AirConstant::Undef => Some(Self {
                elem_bits: bits,
                lanes: vec![0; count as usize],
            }),
            AirConstant::Data(d) if d.len() == count as usize => Some(Self {
                elem_bits: bits,
                lanes: d.iter().map(|&v| mask_bits(v, bits)).collect(),
            }),
            AirConstant::Aggregate(ids) if ids.len() == count as usize => {
                let mut lanes = Vec::with_capacity(ids.len());
                for &id in ids {
                    let elem_c = values.get(id as usize)?.constant.as_ref()?;
                    let raw = match elem_c {
                        AirConstant::Undef => 0,
                        other => other.scalar_bits()?,
                    };
                    lanes.push(mask_bits(raw, bits));
                }
                Some(Self {
                    elem_bits: bits,
                    lanes,
                })
            }
            other if count == 1 => {
                let raw = other.scalar_bits()?;
                Some(Self::scalar(bits, raw))
            }
            _ => None,
        }
    }

    fn from_bytes(ty: &AirType, bytes: &[u8]) -> Option<Self> {
        let (bits, count) = scalar_or_vec_shape(ty)?;
        if bits == 1 {
            let mut lanes = Vec::with_capacity(count as usize);
            for i in 0..count as usize {
                let b = bytes.get(i / 8).copied().unwrap_or(0);
                lanes.push(u64::from((b >> (i % 8)) & 1));
            }
            return Some(Self {
                elem_bits: 1,
                lanes,
            });
        }
        let elem_bytes = (bits as usize).div_ceil(8);
        if elem_bytes == 0 || elem_bytes > 8 {
            return None;
        }
        let mut lanes = Vec::with_capacity(count as usize);
        for i in 0..count as usize {
            let start = i * elem_bytes;
            let mut raw = 0u64;
            for j in 0..elem_bytes {
                if let Some(&b) = bytes.get(start + j) {
                    raw |= u64::from(b) << (j * 8);
                }
            }
            lanes.push(mask_bits(raw, bits));
        }
        Some(Self {
            elem_bits: bits,
            lanes,
        })
    }

    fn write_bytes(&self, dst: &mut [u8]) {
        if self.elem_bits == 1 {
            for (i, &lane) in self.lanes.iter().enumerate() {
                if let Some(slot) = dst.get_mut(i / 8) {
                    if lane & 1 != 0 {
                        *slot |= 1 << (i % 8);
                    } else {
                        *slot &= !(1 << (i % 8));
                    }
                }
            }
            return;
        }
        let elem_bytes = (self.elem_bits as usize).div_ceil(8);
        for (i, &lane) in self.lanes.iter().enumerate() {
            let start = i * elem_bytes;
            let le = lane.to_le_bytes();
            for j in 0..elem_bytes {
                if let Some(slot) = dst.get_mut(start + j) {
                    *slot = le[j];
                }
            }
        }
    }

    fn to_constant(&self, ty: &AirType) -> Option<AirConstant> {
        let (bits, count) = scalar_or_vec_shape(ty)?;
        if self.lanes.len() != count as usize {
            return None;
        }
        if count == 1 {
            let raw = mask_bits(self.lanes[0], bits);
            return Some(match ty {
                AirType::Int(_) => AirConstant::Int(raw as i64),
                AirType::Half => AirConstant::Float16Bits(raw as u16),
                AirType::Float => AirConstant::Float32(f32::from_bits(raw as u32)),
                AirType::Double => AirConstant::Float64(f64::from_bits(raw)),
                _ => return None,
            });
        }
        Some(AirConstant::Data(
            self.lanes.iter().map(|&v| mask_bits(v, bits)).collect(),
        ))
    }
}

fn mask_bits(v: u64, bits: u32) -> u64 {
    if bits >= 64 {
        v
    } else if bits == 0 {
        0
    } else {
        v & ((1u64 << bits) - 1)
    }
}

fn sign_extend(v: u64, bits: u32) -> i64 {
    if bits >= 64 {
        v as i64
    } else if bits == 0 {
        0
    } else {
        let shift = 64 - bits;
        ((v << shift) as i64) >> shift
    }
}

fn scalar_or_vec_shape(ty: &AirType) -> Option<(u32, u32)> {
    let (elem, len) = match ty {
        AirType::Vector {
            elem,
            len: len @ 1..=16,
        } => (elem.as_ref(), *len),
        _ => (ty, 1),
    };
    let bits = match elem {
        AirType::Int(b @ (1 | 8 | 16 | 32 | 64)) => *b,
        AirType::Half => 16,
        AirType::Float => 32,
        AirType::Double => 64,
        _ => return None,
    };
    Some((bits, len))
}

fn serialize_constant_into(
    val_id: u32,
    ty: &AirType,
    values: &[AirValue],
    dst: &mut [u8],
    depth: usize,
) {
    if depth > 16 || dst.is_empty() {
        return;
    }
    let Some(v) = values.get(val_id as usize) else {
        return;
    };
    let Some(c) = v.constant.as_ref() else {
        return;
    };
    if matches!(c, AirConstant::Null | AirConstant::Undef) {
        dst.fill(0);
        return;
    }
    if let Some(cv) = CtorVal::from_constant(ty, c, values) {
        cv.write_bytes(dst);
        return;
    }
    match (ty, c) {
        (AirType::Array { elem, .. }, AirConstant::Aggregate(ids)) => {
            let Some((stride, _)) = layout(elem) else {
                return;
            };
            let stride = stride as usize;
            for (i, &id) in ids.iter().enumerate() {
                let off = i * stride;
                if off >= dst.len() {
                    break;
                }
                let end = (off + stride).min(dst.len());
                serialize_constant_into(id, elem, values, &mut dst[off..end], depth + 1);
            }
        }
        (AirType::Array { elem, .. }, AirConstant::Data(data)) => {
            let Some((stride, _)) = layout(elem) else {
                return;
            };
            let stride = stride as usize;
            for (i, &raw) in data.iter().enumerate() {
                let off = i * stride;
                if off >= dst.len() {
                    break;
                }
                let le = raw.to_le_bytes();
                let n = stride.min(8).min(dst.len() - off);
                dst[off..off + n].copy_from_slice(&le[..n]);
            }
        }
        (AirType::Struct { fields, packed, .. }, AirConstant::Aggregate(ids)) => {
            for (i, (&id, field_ty)) in ids.iter().zip(fields).enumerate() {
                let Some((prefix_end, _)) = field_prefix(&fields[..i], *packed) else {
                    break;
                };
                let Some((fsize, falign)) = layout(field_ty) else {
                    break;
                };
                let align = if *packed { 1 } else { falign };
                let Some(off) = prefix_end.checked_next_multiple_of(align) else {
                    break;
                };
                let off = off as usize;
                if off >= dst.len() {
                    break;
                }
                let end = (off + fsize as usize).min(dst.len());
                serialize_constant_into(id, field_ty, values, &mut dst[off..end], depth + 1);
            }
        }
        _ => {}
    }
}

#[derive(Default)]
struct ConstGlobalState {
    bytes: HashMap<u32, Vec<u8>>,
    defined_fcs: HashSet<u32>,
}

fn eval_binop_lane(opcode: u32, bits: u32, a: u64, b: u64) -> Option<u64> {
    let a = mask_bits(a, bits);
    let b = mask_bits(b, bits);
    let out = match opcode {
        0 => a.wrapping_add(b),
        1 => a.wrapping_sub(b),
        2 => a.wrapping_mul(b),
        3 => (b != 0).then(|| a / b)?,
        4 => {
            let sa = sign_extend(a, bits);
            let sb = sign_extend(b, bits);
            (sb != 0).then(|| sa.wrapping_div(sb) as u64)?
        }
        5 => (b != 0).then(|| a % b)?,
        6 => {
            let sa = sign_extend(a, bits);
            let sb = sign_extend(b, bits);
            (sb != 0).then(|| sa.wrapping_rem(sb) as u64)?
        }
        7 => {
            if b >= u64::from(bits) {
                0
            } else {
                a.wrapping_shl(b as u32)
            }
        }
        8 => {
            if b >= u64::from(bits) {
                0
            } else {
                a.wrapping_shr(b as u32)
            }
        }
        9 => {
            let sa = sign_extend(a, bits);
            let sh = (b.min(63)) as u32;
            (sa >> sh) as u64
        }
        10 => a & b,
        11 => a | b,
        12 => a ^ b,
        _ => return None,
    };
    Some(mask_bits(out, bits))
}

fn eval_icmp_lane(pred: u32, bits: u32, a: u64, b: u64) -> Option<bool> {
    let ua = mask_bits(a, bits);
    let ub = mask_bits(b, bits);
    let sa = sign_extend(ua, bits);
    let sb = sign_extend(ub, bits);
    Some(match pred {
        32 => ua == ub,
        33 => ua != ub,
        34 => ua > ub,
        35 => ua >= ub,
        36 => ua < ub,
        37 => ua <= ub,
        38 => sa > sb,
        39 => sa >= sb,
        40 => sa < sb,
        41 => sa <= sb,
        _ => return None,
    })
}

fn eval_cast_val(opcode: u32, src: &CtorVal, dst_ty: &AirType) -> Option<CtorVal> {
    let (dst_bits, dst_lanes) = scalar_or_vec_shape(dst_ty)?;
    match opcode {
        0 => {
            // trunc
            if src.lanes.len() != dst_lanes as usize {
                return None;
            }
            Some(CtorVal {
                elem_bits: dst_bits,
                lanes: src.lanes.iter().map(|&v| mask_bits(v, dst_bits)).collect(),
            })
        }
        1 => {
            // zext
            if src.lanes.len() != dst_lanes as usize {
                return None;
            }
            Some(CtorVal {
                elem_bits: dst_bits,
                lanes: src
                    .lanes
                    .iter()
                    .map(|&v| mask_bits(mask_bits(v, src.elem_bits), dst_bits))
                    .collect(),
            })
        }
        2 => {
            // sext
            if src.lanes.len() != dst_lanes as usize {
                return None;
            }
            Some(CtorVal {
                elem_bits: dst_bits,
                lanes: src
                    .lanes
                    .iter()
                    .map(|&v| mask_bits(sign_extend(v, src.elem_bits) as u64, dst_bits))
                    .collect(),
            })
        }
        11 => {
            // bitcast
            let src_total = src.elem_bits as usize * src.lanes.len();
            let dst_total = dst_bits as usize * dst_lanes as usize;
            if src_total != dst_total || src.elem_bits < 8 || dst_bits < 8 {
                return None;
            }
            let mut buf = vec![0u8; src_total / 8];
            src.write_bytes(&mut buf);
            CtorVal::from_bytes(dst_ty, &buf)
        }
        _ => None,
    }
}

fn eval_const_globals(
    module_values: &[AirValue],
    defined_funcs: &[AirDefinedFunction],
    fc_meta: &[FunctionConstant],
    fc_values: &[FunctionConstantValue<'_>],
) -> ConstGlobalState {
    let mut state = ConstGlobalState::default();
    let fc_by_gid: HashMap<u32, u32> = fc_meta
        .iter()
        .map(|fc| (fc.global_value_id, fc.index))
        .collect();

    for (gid_usize, v) in module_values.iter().enumerate() {
        let gid = gid_usize as u32;
        let Some(g) = v.global.as_ref() else {
            continue;
        };
        let AirType::Pointer {
            pointee,
            addr_space: 2,
        } = &v.ty
        else {
            continue;
        };
        if v.name
            .as_deref()
            .is_some_and(|n| n.starts_with("llvm.") || n.starts_with("__air_sampler_state"))
        {
            continue;
        }
        let sz = layout(pointee)
            .map(|(s, _)| s as usize)
            .unwrap_or_else(|| pointee.byte_size().max(1) as usize);
        let mut bytes = vec![0u8; sz.max(1)];
        if let Some(&fc_index) = fc_by_gid.get(&gid) {
            if let Some(fc) = fc_values.iter().find(|f| f.index == fc_index) {
                let copy_n = bytes.len().min(fc.data.len());
                bytes[..copy_n].copy_from_slice(&fc.data[..copy_n]);
                state.defined_fcs.insert(gid);
            }
            state.bytes.insert(gid, bytes);
            continue;
        }
        if let Some(init_id) = g.initializer {
            serialize_constant_into(init_id, pointee, module_values, &mut bytes, 0);
        }
        state.bytes.insert(gid, bytes);
    }

    // Interpret global constructors (_GLOBAL__sub_I_*) that compute derived
    // addrspace(2) globals from [[function_constant(N)]] inputs.
    for ctor in defined_funcs {
        if !ctor.name.starts_with("_GLOBAL__sub_I_") || ctor.blocks.is_empty() {
            continue;
        }
        interpret_global_ctor(ctor, &mut state);
    }

    state
}

fn interpret_global_ctor(ctor: &AirDefinedFunction, state: &mut ConstGlobalState) {
    let mut regs: HashMap<u32, CtorVal> = HashMap::new();
    let mut ptr_regs: HashMap<u32, (u32, usize)> = HashMap::new();
    let mut cur_bb: usize = 0;
    let mut prev_bb: Option<u32> = None;

    let read_val = |vid: u32, regs: &HashMap<u32, CtorVal>| -> Option<CtorVal> {
        if let Some(v) = regs.get(&vid) {
            return Some(v.clone());
        }
        let av = ctor.values.get(vid as usize)?;
        let c = av.constant.as_ref()?;
        CtorVal::from_constant(&av.ty, c, &ctor.values)
    };

    let resolve_ptr =
        |vid: u32, ptr_regs: &HashMap<u32, (u32, usize)>, state: &ConstGlobalState| -> Option<(u32, usize)> {
            if let Some(&p) = ptr_regs.get(&vid) {
                return Some(p);
            }
            if state.bytes.contains_key(&vid) {
                return Some((vid, 0));
            }
            if let Some(AirConstant::Gep {
                src_elem_ty,
                ptr,
                indices,
            }) = ctor.values.get(vid as usize).and_then(|v| v.constant.as_ref())
            {
                if state.bytes.contains_key(ptr) {
                    let off = const_gep_offset(src_elem_ty, indices, &ctor.values)?;
                    return Some((*ptr, usize::try_from(off).ok()?));
                }
            }
            None
        };

    for _step in 0..4096 {
        let Some(bb) = ctor.blocks.get(cur_bb) else {
            break;
        };
        let mut next_bb: Option<u32> = None;
        for ins in &bb.instrs {
            match &ins.kind {
                Op::Phi { incoming } => {
                    if let (Some(res), Some(prev)) = (ins.result_id, prev_bb) {
                        if let Some(&(src, _)) = incoming.iter().find(|&&(_, b)| b == prev) {
                            if let Some(v) = read_val(src, &regs) {
                                regs.insert(res, v);
                            } else if let Some(p) = resolve_ptr(src, &ptr_regs, state) {
                                ptr_regs.insert(res, p);
                            }
                        }
                    }
                }
                Op::Gep {
                    src_elem_ty,
                    ptr,
                    indices,
                    ..
                } => {
                    if let (Some(res), Some((gid, base_off))) =
                        (ins.result_id, resolve_ptr(*ptr, &ptr_regs, state))
                    {
                        if let Some(delta) =
                            gep_offset_with_regs(src_elem_ty, indices, &ctor.values, &regs)
                        {
                            if let Some(off) =
                                base_off.checked_add_signed(isize::try_from(delta).unwrap_or(0))
                            {
                                ptr_regs.insert(res, (gid, off));
                            }
                        }
                    }
                }
                Op::Load { ptr, .. } => {
                    if let (Some(res), Some((gid, off))) =
                        (ins.result_id, resolve_ptr(*ptr, &ptr_regs, state))
                    {
                        if let Some(bytes) = state.bytes.get(&gid) {
                            if off <= bytes.len() {
                                if let Some(v) = CtorVal::from_bytes(&ins.result_ty, &bytes[off..])
                                {
                                    regs.insert(res, v);
                                }
                            }
                        }
                    }
                }
                Op::Store { ptr, val, .. } => {
                    if let (Some((gid, off)), Some(v)) =
                        (resolve_ptr(*ptr, &ptr_regs, state), read_val(*val, &regs))
                    {
                        if let Some(bytes) = state.bytes.get_mut(&gid) {
                            if off <= bytes.len() {
                                v.write_bytes(&mut bytes[off..]);
                            }
                        }
                    }
                }
                Op::BinOp {
                    opcode, lhs, rhs, ..
                } => {
                    if let (Some(res), Some(a), Some(b)) =
                        (ins.result_id, read_val(*lhs, &regs), read_val(*rhs, &regs))
                    {
                        if a.lanes.len() == b.lanes.len() && a.elem_bits == b.elem_bits {
                            let mut lanes = Vec::with_capacity(a.lanes.len());
                            let mut ok = true;
                            for (&la, &lb) in a.lanes.iter().zip(&b.lanes) {
                                if let Some(v) = eval_binop_lane(*opcode, a.elem_bits, la, lb) {
                                    lanes.push(v);
                                } else {
                                    ok = false;
                                    break;
                                }
                            }
                            if ok {
                                regs.insert(
                                    res,
                                    CtorVal {
                                        elem_bits: a.elem_bits,
                                        lanes,
                                    },
                                );
                            }
                        }
                    }
                }
                Op::Cast { opcode, src } => {
                    if let Some(res) = ins.result_id {
                        if *opcode == 11 {
                            if let Some(p) = resolve_ptr(*src, &ptr_regs, state) {
                                ptr_regs.insert(res, p);
                                continue;
                            }
                        }
                        if let Some(sv) = read_val(*src, &regs) {
                            if let Some(dv) = eval_cast_val(*opcode, &sv, &ins.result_ty) {
                                regs.insert(res, dv);
                            }
                        }
                    }
                }
                Op::ICmp { pred, lhs, rhs } => {
                    if let (Some(res), Some(a), Some(b)) =
                        (ins.result_id, read_val(*lhs, &regs), read_val(*rhs, &regs))
                    {
                        if a.lanes.len() == b.lanes.len() && a.elem_bits == b.elem_bits {
                            let mut lanes = Vec::with_capacity(a.lanes.len());
                            let mut ok = true;
                            for (&la, &lb) in a.lanes.iter().zip(&b.lanes) {
                                if let Some(c) = eval_icmp_lane(*pred, a.elem_bits, la, lb) {
                                    lanes.push(u64::from(c));
                                } else {
                                    ok = false;
                                    break;
                                }
                            }
                            if ok {
                                regs.insert(res, CtorVal { elem_bits: 1, lanes });
                            }
                        }
                    }
                }
                Op::Select {
                    cond,
                    true_val,
                    false_val,
                } => {
                    if let (Some(res), Some(c), Some(t), Some(f)) = (
                        ins.result_id,
                        read_val(*cond, &regs),
                        read_val(*true_val, &regs),
                        read_val(*false_val, &regs),
                    ) {
                        if t.lanes.len() == f.lanes.len() {
                            let mut lanes = Vec::with_capacity(t.lanes.len());
                            for i in 0..t.lanes.len() {
                                let ci = c.lanes.get(i).copied().unwrap_or(c.lanes[0]);
                                lanes.push(if ci != 0 { t.lanes[i] } else { f.lanes[i] });
                            }
                            regs.insert(
                                res,
                                CtorVal {
                                    elem_bits: t.elem_bits,
                                    lanes,
                                },
                            );
                        }
                    }
                }
                Op::ExtractElement { vec, idx } => {
                    if let (Some(res), Some(v), Some(i)) =
                        (ins.result_id, read_val(*vec, &regs), read_val(*idx, &regs))
                    {
                        let lane = v
                            .lanes
                            .get(i.lanes[0] as usize)
                            .copied()
                            .unwrap_or(0);
                        regs.insert(res, CtorVal::scalar(v.elem_bits, lane));
                    }
                }
                Op::InsertElement { vec, elt, idx } => {
                    if let (Some(res), Some(mut v), Some(e), Some(i)) = (
                        ins.result_id,
                        read_val(*vec, &regs).or_else(|| CtorVal::zero_for(&ins.result_ty)),
                        read_val(*elt, &regs),
                        read_val(*idx, &regs),
                    ) {
                        if let Some(slot) = v.lanes.get_mut(i.lanes[0] as usize) {
                            *slot = mask_bits(e.lanes[0], v.elem_bits);
                        }
                        regs.insert(res, v);
                    }
                }
                Op::ShuffleVector { lhs, rhs, mask } => {
                    if let (Some(res), Some(x), Some(y), Some(m)) = (
                        ins.result_id,
                        read_val(*lhs, &regs),
                        read_val(*rhs, &regs),
                        read_val(*mask, &regs),
                    ) {
                        let mut lanes = Vec::with_capacity(m.lanes.len());
                        for &lane_idx in &m.lanes {
                            let j = lane_idx as usize;
                            let val = if j < x.lanes.len() {
                                x.lanes[j]
                            } else if j < x.lanes.len() + y.lanes.len() {
                                y.lanes[j - x.lanes.len()]
                            } else {
                                0
                            };
                            lanes.push(val);
                        }
                        regs.insert(
                            res,
                            CtorVal {
                                elem_bits: x.elem_bits,
                                lanes,
                            },
                        );
                    }
                }
                Op::Call {
                    callee_name, args, ..
                } => {
                    let Some(res) = ins.result_id else {
                        continue;
                    };
                    if callee_name.starts_with("air.is_function_constant_defined") {
                        let is_def = args
                            .first()
                            .is_some_and(|id| state.defined_fcs.contains(id));
                        let bits = scalar_or_vec_shape(&ins.result_ty).map_or(1, |(b, _)| b);
                        regs.insert(res, CtorVal::scalar(bits, u64::from(is_def)));
                    } else if callee_name.starts_with("air.normalize_function_constant_predicate") {
                        let v = args
                            .first()
                            .and_then(|&id| read_val(id, &regs))
                            .map_or(0, |cv| u64::from(cv.lanes.first().copied().unwrap_or(0) != 0));
                        let bits = scalar_or_vec_shape(&ins.result_ty).map_or(1, |(b, _)| b);
                        regs.insert(res, CtorVal::scalar(bits, v));
                    } else if callee_name.starts_with("air.is_uniform") {
                        if ins.result_ty == AirType::Int(1) {
                            regs.insert(res, CtorVal::scalar(1, 1));
                        } else if let Some(v) = args.first().and_then(|&id| read_val(id, &regs)) {
                            regs.insert(res, v);
                        }
                    } else if callee_name.starts_with("llvm.expect") {
                        if let Some(v) = args.first().and_then(|&id| read_val(id, &regs)) {
                            regs.insert(res, v);
                        }
                    }
                }
                Op::Br {
                    true_bb,
                    false_bb,
                    cond,
                } => {
                    next_bb = match (cond, false_bb) {
                        (Some(c), Some(fbb)) => {
                            let taken = read_val(*c, &regs)
                                .is_some_and(|v| v.lanes.first().copied().unwrap_or(0) != 0);
                            Some(if taken { *true_bb } else { *fbb })
                        }
                        _ => Some(*true_bb),
                    };
                }
                Op::Switch {
                    selector,
                    default,
                    cases,
                } => {
                    let sel = read_val(*selector, &regs)
                        .and_then(|v| v.lanes.first().copied())
                        .unwrap_or(0);
                    next_bb = Some(
                        cases
                            .iter()
                            .find_map(|&(k, bb_id)| (k == sel).then_some(bb_id))
                            .unwrap_or(*default),
                    );
                }
                Op::Ret { .. } | Op::Unreachable => {
                    next_bb = None;
                }
                _ => {}
            }
        }
        let Some(target) = next_bb else {
            break;
        };
        prev_bb = Some(bb.id);
        let Some(idx) = ctor.blocks.iter().position(|b| b.id == target) else {
            break;
        };
        cur_bb = idx;
    }
}

fn const_gep_offset(src_elem_ty: &AirType, indices: &[u32], values: &[AirValue]) -> Option<i64> {
    let mut ty = src_elem_ty;
    let mut total: i64 = 0;
    for (pos, &idx_id) in indices.iter().enumerate() {
        let idx = match values.get(idx_id as usize)?.constant.as_ref()? {
            AirConstant::Null => 0i64,
            AirConstant::Int(n) => *n,
            _ => return None,
        };
        if pos > 0 {
            match ty {
                AirType::Struct { fields, packed, .. } => {
                    let i = usize::try_from(idx).ok()?;
                    ty = fields.get(i)?;
                    let (end, _) = field_prefix(&fields[..i], *packed)?;
                    let align = if *packed { 1 } else { layout(ty)?.1 };
                    let delta = i64::from(end.checked_next_multiple_of(align)?);
                    total = total.checked_add(delta)?;
                    continue;
                }
                AirType::Array { elem, .. } | AirType::Vector { elem, .. } => ty = elem,
                _ => return None,
            }
        }
        let stride = i64::from(layout(ty)?.0);
        total = total.checked_add(stride.checked_mul(idx)?)?;
    }
    Some(total)
}

fn gep_offset_with_regs(
    src_elem_ty: &AirType,
    indices: &[u32],
    values: &[AirValue],
    regs: &HashMap<u32, CtorVal>,
) -> Option<i64> {
    let mut ty = src_elem_ty;
    let mut total: i64 = 0;
    for (pos, &idx_id) in indices.iter().enumerate() {
        let idx = if let Some(cv) = regs.get(&idx_id) {
            sign_extend(cv.lanes.first().copied().unwrap_or(0), cv.elem_bits)
        } else {
            match values.get(idx_id as usize)?.constant.as_ref()? {
                AirConstant::Null => 0i64,
                AirConstant::Int(n) => *n,
                _ => return None,
            }
        };
        if pos > 0 {
            match ty {
                AirType::Struct { fields, packed, .. } => {
                    let i = usize::try_from(idx).ok()?;
                    ty = fields.get(i)?;
                    let (end, _) = field_prefix(&fields[..i], *packed)?;
                    let align = if *packed { 1 } else { layout(ty)?.1 };
                    let delta = i64::from(end.checked_next_multiple_of(align)?);
                    total = total.checked_add(delta)?;
                    continue;
                }
                AirType::Array { elem, .. } | AirType::Vector { elem, .. } => ty = elem,
                _ => return None,
            }
        }
        let stride = i64::from(layout(ty)?.0);
        total = total.checked_add(stride.checked_mul(idx)?)?;
    }
    Some(total)
}

fn fold_const_global_loads(
    blocks: &mut [AirBlock],
    values: &mut [AirValue],
    state: &ConstGlobalState,
) {
    if state.bytes.is_empty() && state.defined_fcs.is_empty() {
        return;
    }
    // Track pointers derived from addrspace(2) constant globals via constant GEP / bitcast.
    let mut cg_ptrs: HashMap<u32, (u32, usize)> = HashMap::new();
    for &gid in state.bytes.keys() {
        cg_ptrs.insert(gid, (gid, 0));
    }
    for (vid, v) in values.iter().enumerate() {
        if let Some(AirConstant::Gep {
            src_elem_ty,
            ptr,
            indices,
        }) = v.constant.as_ref()
        {
            if let Some(&(gid, base)) = cg_ptrs.get(ptr) {
                if let Some(delta) = const_gep_offset(src_elem_ty, indices, values) {
                    if let Ok(d) = isize::try_from(delta) {
                        if let Some(off) = base.checked_add_signed(d) {
                            cg_ptrs.insert(vid as u32, (gid, off));
                        }
                    }
                }
            }
        }
    }
    for bb in blocks.iter() {
        for ins in &bb.instrs {
            let Some(res) = ins.result_id else {
                continue;
            };
            match &ins.kind {
                Op::Cast { opcode: 11, src } => {
                    if let Some(&p) = cg_ptrs.get(src) {
                        cg_ptrs.insert(res, p);
                    }
                }
                Op::Gep {
                    src_elem_ty,
                    ptr,
                    indices,
                    ..
                } => {
                    if let Some(&(gid, base)) = cg_ptrs.get(ptr) {
                        if let Some(delta) = const_gep_offset(src_elem_ty, indices, values) {
                            if let Ok(d) = isize::try_from(delta) {
                                if let Some(off) = base.checked_add_signed(d) {
                                    cg_ptrs.insert(res, (gid, off));
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    for bb in blocks.iter_mut() {
        bb.instrs.retain(|ins| match &ins.kind {
            Op::Load { ptr, .. } => {
                if let (Some(res), Some(&(gid, off))) = (ins.result_id, cg_ptrs.get(ptr)) {
                    if let Some(bytes) = state.bytes.get(&gid) {
                        if off <= bytes.len() {
                            if let Some(cv) = CtorVal::from_bytes(&ins.result_ty, &bytes[off..]) {
                                if let Some(c) = cv.to_constant(&ins.result_ty) {
                                    if let Some(slot) = values.get_mut(res as usize) {
                                        slot.constant = Some(c);
                                        return false;
                                    }
                                }
                            }
                        }
                    }
                }
                true
            }
            Op::Call {
                callee_name, args, ..
            } if callee_name.starts_with("air.is_function_constant_defined") => {
                if let Some(res) = ins.result_id {
                    let is_def = args
                        .first()
                        .is_some_and(|id| state.defined_fcs.contains(id));
                    if let Some(slot) = values.get_mut(res as usize) {
                        slot.constant = Some(AirConstant::Int(i64::from(is_def)));
                        return false;
                    }
                }
                true
            }
            Op::Call {
                callee_name, args, ..
            } if callee_name.starts_with("air.normalize_function_constant_predicate") => {
                if let (Some(res), Some(&arg0)) = (ins.result_id, args.first()) {
                    if let Some(c) = values
                        .get(arg0 as usize)
                        .and_then(|v| v.constant.as_ref())
                        .and_then(|c| c.scalar_bits())
                    {
                        if let Some(slot) = values.get_mut(res as usize) {
                            slot.constant = Some(AirConstant::Int(i64::from(c != 0)));
                            return false;
                        }
                    }
                }
                true
            }
            _ => true,
        });
    }
}

fn strip_visible_suffix(name: &str) -> &str {
    name.strip_suffix(".MTL_VISIBLE_FN_REF")
        .or_else(|| name.strip_suffix(".MTL_INTERSECTION_FN_REF"))
        .unwrap_or(name)
}

fn remap_val(id: u32, map: &HashMap<u32, u32>) -> u32 {
    map.get(&id).copied().unwrap_or(id)
}

fn remap_op_vals(op: &mut Op, map: &HashMap<u32, u32>) {
    let r = |id: &mut u32| *id = remap_val(*id, map);
    match op {
        Op::BinOp { lhs, rhs, .. } | Op::FCmp { lhs, rhs, .. } | Op::ICmp { lhs, rhs, .. } => {
            r(lhs);
            r(rhs);
        }
        Op::Cast { src, .. } | Op::FNeg { src, .. } | Op::Freeze { src } => r(src),
        Op::Gep { ptr, indices, .. } => {
            r(ptr);
            for i in indices {
                r(i);
            }
        }
        Op::Alloca { count, .. } => r(count),
        Op::Load { ptr, .. } => r(ptr),
        Op::Store { ptr, val, .. } => {
            r(ptr);
            r(val);
        }
        Op::Switch { selector, .. } => r(selector),
        Op::Br { cond, .. } => {
            if let Some(c) = cond {
                r(c);
            }
        }
        Op::Ret { val } => {
            if let Some(v) = val {
                r(v);
            }
        }
        Op::Select {
            cond,
            true_val,
            false_val,
        } => {
            r(cond);
            r(true_val);
            r(false_val);
        }
        Op::Phi { incoming } => {
            for (v, _) in incoming {
                r(v);
            }
        }
        Op::InsertValue {
            aggregate, value, ..
        } => {
            r(aggregate);
            r(value);
        }
        Op::ExtractValue { aggregate, .. } => r(aggregate),
        Op::ExtractElement { vec, idx } => {
            r(vec);
            r(idx);
        }
        Op::InsertElement { vec, elt, idx } => {
            r(vec);
            r(elt);
            r(idx);
        }
        Op::ShuffleVector { lhs, rhs, mask } => {
            r(lhs);
            r(rhs);
            r(mask);
        }
        Op::Call { args, .. } => {
            for a in args {
                r(a);
            }
        }
        Op::Unreachable | Op::Unknown { .. } => {}
    }
}

fn remap_op_blocks(op: &mut Op, bb_map: &HashMap<u32, u32>) {
    let r = |id: &mut u32| {
        if let Some(&mapped) = bb_map.get(id) {
            *id = mapped;
        }
    };
    match op {
        Op::Br {
            true_bb, false_bb, ..
        } => {
            r(true_bb);
            if let Some(f) = false_bb {
                r(f);
            }
        }
        Op::Switch { default, cases, .. } => {
            r(default);
            for (_, dst) in cases {
                r(dst);
            }
        }
        Op::Phi { incoming } => {
            for (_, pred) in incoming {
                r(pred);
            }
        }
        _ => {}
    }
}

fn substitute_values(blocks: &mut [AirBlock], subst: &HashMap<u32, u32>) {
    if subst.is_empty() {
        return;
    }
    let mut resolved: HashMap<u32, u32> = HashMap::with_capacity(subst.len());
    for &k in subst.keys() {
        let mut cur = k;
        for _ in 0..32 {
            let Some(&next) = subst.get(&cur) else {
                break;
            };
            if next == cur {
                break;
            }
            cur = next;
        }
        resolved.insert(k, cur);
    }
    for bb in blocks.iter_mut() {
        for ins in &mut bb.instrs {
            remap_op_vals(&mut ins.kind, &resolved);
        }
    }
}

struct PreparedCallee {
    func: AirDefinedFunction,
    same_module: bool,
}

fn inline_call_site(
    caller: &mut AirKernel,
    bb_idx: usize,
    call_idx: usize,
    callee: &PreparedCallee,
) -> Result<(), String> {
    let call_ins = caller.blocks[bb_idx].instrs[call_idx].clone();
    let Op::Call { args, .. } = &call_ins.kind else {
        return Ok(());
    };
    let call_res_id = call_ins.result_id;
    let old_bb_id = caller.blocks[bb_idx].id;

    let f = &callee.func;
    if f.blocks.is_empty() {
        return Err(format!("cannot inline empty function @{}", f.name));
    }

    // Build callee -> caller value ID map.
    let mut val_map: HashMap<u32, u32> = HashMap::new();
    let first_arg = f.first_arg_val_id as usize;
    let num_params = f.param_tys.len();
    for p in 0..num_params {
        if let Some(&arg_id) = args.get(p) {
            val_map.insert((first_arg + p) as u32, arg_id);
        }
    }

    for (vid_usize, av) in f.values.iter().enumerate() {
        let vid = vid_usize as u32;
        if val_map.contains_key(&vid) {
            continue;
        }
        if callee.same_module && vid_usize < first_arg {
            val_map.insert(vid, vid);
            continue;
        }
        let new_id = caller.values.len() as u32;
        let mut cloned = av.clone();
        if let Some(c) = cloned.constant.as_mut() {
            match c {
                AirConstant::Aggregate(ids) => {
                    for id in ids {
                        *id = remap_val(*id, &val_map);
                    }
                }
                AirConstant::Gep { ptr, indices, .. } => {
                    *ptr = remap_val(*ptr, &val_map);
                    for i in indices {
                        *i = remap_val(*i, &val_map);
                    }
                }
                _ => {}
            }
        }
        caller.values.push(cloned);
        val_map.insert(vid, new_id);
    }

    // Remap callee block IDs.
    let max_bb_id = caller.blocks.iter().map(|b| b.id).max().unwrap_or(0);
    let mut next_bb_id = max_bb_id + 1;
    let mut bb_map: HashMap<u32, u32> = HashMap::new();
    for b in &f.blocks {
        bb_map.insert(b.id, next_bb_id);
        next_bb_id += 1;
    }
    let cont_bb_id = next_bb_id;
    let callee_entry_bb_id = bb_map[&f.blocks[0].id];

    // Clone callee blocks, hoisting static allocas to caller bb0 and rewriting Ret -> Br(cont_bb).
    let mut hoisted_allocas: Vec<AirInstr> = Vec::new();
    let mut ret_incoming: Vec<(u32, u32)> = Vec::new();
    let mut new_blocks: Vec<AirBlock> = Vec::with_capacity(f.blocks.len() + 1);

    for (b_pos, b) in f.blocks.iter().enumerate() {
        let new_bid = bb_map[&b.id];
        let mut instrs = Vec::with_capacity(b.instrs.len());
        for ins in &b.instrs {
            let mut cloned = ins.clone();
            if let Some(rid) = cloned.result_id.as_mut() {
                *rid = remap_val(*rid, &val_map);
            }
            remap_op_vals(&mut cloned.kind, &val_map);
            remap_op_blocks(&mut cloned.kind, &bb_map);
            if b_pos == 0 && matches!(cloned.kind, Op::Alloca { .. }) {
                hoisted_allocas.push(cloned);
                continue;
            }
            if let Op::Ret { val } = cloned.kind {
                if let Some(v) = val {
                    ret_incoming.push((v, new_bid));
                }
                instrs.push(AirInstr {
                    result_id: None,
                    result_ty: AirType::Void,
                    kind: Op::Br {
                        true_bb: cont_bb_id,
                        false_bb: None,
                        cond: None,
                    },
                });
            } else {
                instrs.push(cloned);
            }
        }
        new_blocks.push(AirBlock {
            id: new_bid,
            instrs,
        });
    }

    // Split caller block at call_idx.
    let tail = caller.blocks[bb_idx].instrs.split_off(call_idx + 1);
    caller.blocks[bb_idx].instrs.pop(); // remove the Call
    caller.blocks[bb_idx].instrs.push(AirInstr {
        result_id: None,
        result_ty: AirType::Void,
        kind: Op::Br {
            true_bb: callee_entry_bb_id,
            false_bb: None,
            cond: None,
        },
    });

    // Update any caller PHIs referencing old_bb_id -> cont_bb_id.
    for b in &mut caller.blocks {
        for ins in &mut b.instrs {
            if let Op::Phi { incoming } = &mut ins.kind {
                for (_, pred) in incoming {
                    if *pred == old_bb_id {
                        *pred = cont_bb_id;
                    }
                }
            }
        }
    }

    let mut cont_instrs = Vec::with_capacity(tail.len() + 1);
    if let Some(res_id) = call_res_id {
        if ret_incoming.is_empty() {
            return Err(format!(
                "inlined non-void function @{} has no return value",
                f.name
            ));
        }
        // Coerce return value types via bitcast if needed? Same type expected.
        cont_instrs.push(AirInstr {
            result_id: Some(res_id),
            result_ty: call_ins.result_ty.clone(),
            kind: Op::Phi {
                incoming: ret_incoming,
            },
        });
    }
    cont_instrs.extend(tail);
    new_blocks.push(AirBlock {
        id: cont_bb_id,
        instrs: cont_instrs,
    });

    if !hoisted_allocas.is_empty() {
        let insert_pos = caller.blocks[0]
            .instrs
            .iter()
            .position(|i| !matches!(i.kind, Op::Alloca { .. }))
            .unwrap_or(0);
        caller.blocks[0]
            .instrs
            .splice(insert_pos..insert_pos, hoisted_allocas);
    }

    caller.blocks.extend(new_blocks);
    Ok(())
}

fn eval_constant_fold_step(blocks: &mut [AirBlock], values: &mut [AirValue]) -> bool {
    let mut changed = false;
    let mut subst: HashMap<u32, u32> = HashMap::new();

    for bb in blocks.iter_mut() {
        let mut keep = Vec::with_capacity(bb.instrs.len());
        for ins in bb.instrs.drain(..) {
            if let Op::Phi { ref incoming } = ins.kind {
                if let Some(res) = ins.result_id {
                    let mut uniq: Option<u32> = None;
                    let mut same = true;
                    for &(v, _) in incoming {
                        if v == res {
                            continue;
                        }
                        match uniq {
                            None => uniq = Some(v),
                            Some(u) if u == v => {}
                            _ => {
                                same = false;
                                break;
                            }
                        }
                    }
                    if same {
                        if let Some(u) = uniq {
                            subst.insert(res, u);
                            changed = true;
                            continue;
                        }
                    }
                }
            }

            if let Op::Call {
                ref callee_name,
                ref args,
                ..
            } = ins.kind
            {
                if callee_name.starts_with("air.is_uniform") {
                    if let Some(res) = ins.result_id {
                        if ins.result_ty == AirType::Int(1) {
                            if let Some(slot) = values.get_mut(res as usize) {
                                slot.constant = Some(AirConstant::Int(1));
                                changed = true;
                                continue;
                            }
                        } else if let Some(&arg0) = args.first() {
                            if values.get(arg0 as usize).is_some_and(|v| v.ty == ins.result_ty) {
                                subst.insert(res, arg0);
                                changed = true;
                                continue;
                            }
                        }
                    }
                } else if callee_name.starts_with("llvm.expect") {
                    if let (Some(res), Some(&arg0)) = (ins.result_id, args.first()) {
                        subst.insert(res, arg0);
                        changed = true;
                        continue;
                    }
                } else if callee_name == "llvm.assume" {
                    changed = true;
                    continue;
                }
            }

            // Try folding pure scalar/vector constant operations.
            if let Some(res) = ins.result_id {
                let folded = try_fold_const_instr(&ins, values);
                if let Some(c) = folded {
                    if let Some(slot) = values.get_mut(res as usize) {
                        slot.constant = Some(c);
                        changed = true;
                        continue;
                    }
                }
                if let Op::Select {
                    cond,
                    true_val,
                    false_val,
                } = ins.kind
                {
                    if let Some(cv) = values
                        .get(cond as usize)
                        .and_then(|v| v.constant.as_ref())
                        .and_then(|c| c.scalar_bits())
                    {
                        subst.insert(res, if cv != 0 { true_val } else { false_val });
                        changed = true;
                        continue;
                    }
                }
            }

            keep.push(ins);
        }
        bb.instrs = keep;
    }

    if !subst.is_empty() {
        substitute_values(blocks, &subst);
    }

    // Fold constant branch/switch terminators.
    for bb in blocks.iter_mut() {
        let Some(term) = bb.instrs.last_mut() else {
            continue;
        };
        match &term.kind {
            Op::Br {
                true_bb,
                false_bb: Some(fbb),
                cond: Some(c),
            } => {
                if let Some(bits) = values
                    .get(*c as usize)
                    .and_then(|v| v.constant.as_ref())
                    .and_then(|k| k.scalar_bits())
                {
                    let dst = if bits != 0 { *true_bb } else { *fbb };
                    term.kind = Op::Br {
                        true_bb: dst,
                        false_bb: None,
                        cond: None,
                    };
                    changed = true;
                }
            }
            Op::Switch {
                selector,
                default,
                cases,
            } => {
                if let Some(sel) = values
                    .get(*selector as usize)
                    .and_then(|v| v.constant.as_ref())
                    .and_then(|k| k.scalar_bits())
                {
                    let width = match values.get(*selector as usize).map(|v| &v.ty) {
                        Some(AirType::Int(b)) => *b,
                        _ => 64,
                    };
                    let key = mask_bits(sel, width);
                    let dst = cases
                        .iter()
                        .find_map(|&(k, b)| (k == key).then_some(b))
                        .unwrap_or(*default);
                    term.kind = Op::Br {
                        true_bb: dst,
                        false_bb: None,
                        cond: None,
                    };
                    changed = true;
                }
            }
            _ => {}
        }
    }

    changed
}

fn try_fold_const_instr(ins: &AirInstr, values: &[AirValue]) -> Option<AirConstant> {
    let get = |id: u32| -> Option<CtorVal> {
        let av = values.get(id as usize)?;
        let c = av.constant.as_ref()?;
        CtorVal::from_constant(&av.ty, c, values)
    };
    match &ins.kind {
        Op::BinOp {
            opcode, lhs, rhs, ..
        } if !ins.result_ty.is_float_or_float_vec() => {
            let a = get(*lhs)?;
            let b = get(*rhs)?;
            if a.lanes.len() != b.lanes.len() || a.elem_bits != b.elem_bits {
                return None;
            }
            let mut lanes = Vec::with_capacity(a.lanes.len());
            for (&la, &lb) in a.lanes.iter().zip(&b.lanes) {
                lanes.push(eval_binop_lane(*opcode, a.elem_bits, la, lb)?);
            }
            CtorVal {
                elem_bits: a.elem_bits,
                lanes,
            }
            .to_constant(&ins.result_ty)
        }
        Op::Cast { opcode, src } if matches!(opcode, 0 | 1 | 2 | 11) => {
            let sv = get(*src)?;
            eval_cast_val(*opcode, &sv, &ins.result_ty)?.to_constant(&ins.result_ty)
        }
        Op::ICmp { pred, lhs, rhs } => {
            let a = get(*lhs)?;
            let b = get(*rhs)?;
            if a.lanes.len() != b.lanes.len() || a.elem_bits != b.elem_bits {
                return None;
            }
            let mut lanes = Vec::with_capacity(a.lanes.len());
            for (&la, &lb) in a.lanes.iter().zip(&b.lanes) {
                lanes.push(u64::from(eval_icmp_lane(*pred, a.elem_bits, la, lb)?));
            }
            CtorVal {
                elem_bits: 1,
                lanes,
            }
            .to_constant(&ins.result_ty)
        }
        Op::ExtractElement { vec, idx } => {
            let v = get(*vec)?;
            let i = get(*idx)?;
            let lane = *v.lanes.get(i.lanes[0] as usize)?;
            CtorVal::scalar(v.elem_bits, lane).to_constant(&ins.result_ty)
        }
        Op::InsertElement { vec, elt, idx } => {
            let mut v = get(*vec)?;
            let e = get(*elt)?;
            let i = get(*idx)?;
            let slot = v.lanes.get_mut(i.lanes[0] as usize)?;
            *slot = mask_bits(e.lanes[0], v.elem_bits);
            v.to_constant(&ins.result_ty)
        }
        Op::Call {
            callee_name, args, ..
        } if callee_name.starts_with("air.any.") || callee_name.starts_with("air.all.") => {
            let v = get(*args.first()?)?;
            let out = if callee_name.starts_with("air.all.") {
                v.lanes.iter().all(|&x| x != 0)
            } else {
                v.lanes.iter().any(|&x| x != 0)
            };
            Some(AirConstant::Int(i64::from(out)))
        }
        _ => None,
    }
}

fn block_successors(bb: &AirBlock) -> Vec<u32> {
    let Some(term) = bb.instrs.last() else {
        return Vec::new();
    };
    match &term.kind {
        Op::Br {
            true_bb, false_bb, ..
        } => {
            let mut v = vec![*true_bb];
            if let Some(f) = false_bb {
                if *f != *true_bb {
                    v.push(*f);
                }
            }
            v
        }
        Op::Switch { default, cases, .. } => {
            let mut v = vec![*default];
            for &(_, dst) in cases {
                if !v.contains(&dst) {
                    v.push(dst);
                }
            }
            v
        }
        _ => Vec::new(),
    }
}

fn prune_and_renumber_blocks(blocks: &mut Vec<AirBlock>) -> bool {
    if blocks.is_empty() {
        return false;
    }
    let id_to_idx: HashMap<u32, usize> = blocks
        .iter()
        .enumerate()
        .map(|(i, b)| (b.id, i))
        .collect();
    let mut reachable: HashSet<u32> = HashSet::new();
    let mut queue = VecDeque::new();
    let entry_id = blocks[0].id;
    reachable.insert(entry_id);
    queue.push_back(entry_id);
    while let Some(bid) = queue.pop_front() {
        if let Some(&idx) = id_to_idx.get(&bid) {
            for succ in block_successors(&blocks[idx]) {
                if reachable.insert(succ) {
                    queue.push_back(succ);
                }
            }
        }
    }

    let orig_len = blocks.len();
    blocks.retain(|b| reachable.contains(&b.id));

    // Compute live predecessor sets to trim stale PHI edges.
    let mut preds: HashMap<u32, HashSet<u32>> = HashMap::new();
    for b in blocks.iter() {
        for succ in block_successors(b) {
            preds.entry(succ).or_default().insert(b.id);
        }
    }
    let mut phi_trimmed = false;
    for b in blocks.iter_mut() {
        let live_preds = preds.get(&b.id);
        for ins in &mut b.instrs {
            if let Op::Phi { incoming } = &mut ins.kind {
                let before = incoming.len();
                incoming.retain(|&(_, p)| live_preds.is_some_and(|s| s.contains(&p)));
                if incoming.len() != before {
                    phi_trimmed = true;
                }
            }
        }
    }

    // Renumber block IDs densely 0..N.
    let mut bb_map: HashMap<u32, u32> = HashMap::with_capacity(blocks.len());
    let mut needs_renumber = false;
    for (i, b) in blocks.iter().enumerate() {
        bb_map.insert(b.id, i as u32);
        if b.id != i as u32 {
            needs_renumber = true;
        }
    }
    if needs_renumber {
        for (i, b) in blocks.iter_mut().enumerate() {
            b.id = i as u32;
            for ins in &mut b.instrs {
                remap_op_blocks(&mut ins.kind, &bb_map);
            }
        }
    }

    blocks.len() != orig_len || phi_trimmed || needs_renumber
}

fn merge_linear_blocks(blocks: &mut Vec<AirBlock>) -> bool {
    let mut preds: HashMap<u32, Vec<u32>> = HashMap::new();
    for b in blocks.iter() {
        for succ in block_successors(b) {
            preds.entry(succ).or_default().push(b.id);
        }
    }
    let mut merged = false;
    let mut idx = 0;
    while idx < blocks.len() {
        let a_id = blocks[idx].id;
        let target = match blocks[idx].instrs.last().map(|i| &i.kind) {
            Some(Op::Br {
                true_bb,
                false_bb: None,
                cond: None,
            }) => Some(*true_bb),
            _ => None,
        };
        let Some(b_id) = target else {
            idx += 1;
            continue;
        };
        if b_id == a_id || b_id == blocks[0].id {
            idx += 1;
            continue;
        }
        let single_pred = preds
            .get(&b_id)
            .is_some_and(|p| p.len() == 1 && p[0] == a_id);
        if !single_pred {
            idx += 1;
            continue;
        }
        let Some(b_idx) = blocks.iter().position(|b| b.id == b_id) else {
            idx += 1;
            continue;
        };
        if blocks[b_idx]
            .instrs
            .iter()
            .any(|i| matches!(i.kind, Op::Phi { .. }))
        {
            idx += 1;
            continue;
        }
        let mut b_block = blocks.remove(b_idx);
        let a_idx = blocks.iter().position(|b| b.id == a_id).unwrap();
        blocks[a_idx].instrs.pop(); // drop unconditional Br(b_id)
        blocks[a_idx].instrs.append(&mut b_block.instrs);
        for blk in blocks.iter_mut() {
            for ins in &mut blk.instrs {
                if let Op::Phi { incoming } = &mut ins.kind {
                    for (_, p) in incoming {
                        if *p == b_id {
                            *p = a_id;
                        }
                    }
                }
            }
        }
        merged = true;
        // Recompute preds cleanly on next pass.
        break;
    }
    if merged {
        prune_and_renumber_blocks(blocks);
    }
    merged
}

fn fold_and_prune(blocks: &mut Vec<AirBlock>, values: &mut [AirValue]) {
    for _ in 0..32 {
        let a = eval_constant_fold_step(blocks, values);
        let b = prune_and_renumber_blocks(blocks);
        let c = merge_linear_blocks(blocks);
        if !a && !b && !c {
            break;
        }
    }
}

/// Forward constant-offset stores to loads on non-escaping bb0 allocas that are
/// only initialized in bb0 (e.g. `_MPSNDArrays` wrapper structs). Eliminates
/// dead allocas completely so pointer provenance and zero scratch are preserved.
fn forward_static_allocas(k: &mut AirKernel) {
    if k.blocks.is_empty() {
        return;
    }
    // Collect bb0 allocas with constant count.
    let mut allocas: HashSet<u32> = HashSet::new();
    for ins in &k.blocks[0].instrs {
        if let (Some(id), Op::Alloca { .. }) = (ins.result_id, &ins.kind) {
            allocas.insert(id);
        }
    }
    if allocas.is_empty() {
        return;
    }

    // Track (alloca_id, byte_offset) for derived pointers, and mark escaped allocas.
    let mut ptr_map: HashMap<u32, (u32, i64)> = HashMap::new();
    for &a in &allocas {
        ptr_map.insert(a, (a, 0));
    }
    let mut escaped: HashSet<u32> = HashSet::new();

    for (bb_pos, bb) in k.blocks.iter().enumerate() {
        for ins in &bb.instrs {
            match &ins.kind {
                Op::Alloca { .. } => {}
                Op::Cast { opcode: 11, src } => {
                    if let (Some(res), Some(&loc)) = (ins.result_id, ptr_map.get(src)) {
                        ptr_map.insert(res, loc);
                    }
                }
                Op::Gep {
                    src_elem_ty,
                    ptr,
                    indices,
                    ..
                } => {
                    if let Some(&(aid, base)) = ptr_map.get(ptr) {
                        if let Some(delta) = const_gep_offset(src_elem_ty, indices, &k.values) {
                            if let (Some(res), Some(off)) = (ins.result_id, base.checked_add(delta))
                            {
                                ptr_map.insert(res, (aid, off));
                            } else {
                                escaped.insert(aid);
                            }
                        } else {
                            escaped.insert(aid);
                        }
                    }
                }
                Op::Load { ptr, .. } => {
                    if let Some(&(aid, off)) = ptr_map.get(ptr) {
                        if off < 0 {
                            escaped.insert(aid);
                        }
                    }
                }
                Op::Store { ptr, val, .. } => {
                    // Storing the address of an alloca into memory escapes it.
                    if let Some(&(aid, _)) = ptr_map.get(val) {
                        escaped.insert(aid);
                    }
                    if let Some(&(aid, off)) = ptr_map.get(ptr) {
                        if bb_pos != 0 || off < 0 {
                            escaped.insert(aid);
                        }
                    }
                }
                Op::Call { callee_name, .. }
                    if callee_name.starts_with("llvm.lifetime.")
                        || callee_name.starts_with("llvm.dbg.")
                        || callee_name.starts_with("llvm.invariant.") => {}
                other => {
                    for op in crate::provenance::operands(other) {
                        if let Some(&(aid, _)) = ptr_map.get(&op) {
                            escaped.insert(aid);
                        }
                    }
                }
            }
        }
    }

    let candidates: HashSet<u32> = allocas.difference(&escaped).copied().collect();
    if candidates.is_empty() {
        return;
    }

    // Walk bb0 in order to record the exact value stored at each (alloca, offset)
    // and ensure no overlapping partial writes or bb0 reads-before-later-writes occur.
    #[derive(Clone)]
    struct StoredField {
        val: u32,
        size: u32,
    }
    let mut stores: HashMap<(u32, i64), StoredField> = HashMap::new();
    let mut bad_allocas: HashSet<u32> = HashSet::new();
    let mut read_in_bb0: HashSet<(u32, i64)> = HashSet::new();

    for ins in &k.blocks[0].instrs {
        match &ins.kind {
            Op::Load { ptr, .. } => {
                if let Some(&(aid, off)) = ptr_map.get(ptr) {
                    if candidates.contains(&aid) {
                        read_in_bb0.insert((aid, off));
                    }
                }
            }
            Op::Store { ptr, val, .. } => {
                if let Some(&(aid, off)) = ptr_map.get(ptr) {
                    if !candidates.contains(&aid) {
                        continue;
                    }
                    if read_in_bb0.contains(&(aid, off)) {
                        bad_allocas.insert(aid);
                        continue;
                    }
                    let Some((sz, _)) = k
                        .values
                        .get(*val as usize)
                        .and_then(|v| layout(&v.ty))
                    else {
                        bad_allocas.insert(aid);
                        continue;
                    };
                    // Reject overlapping writes at different offsets.
                    let overlaps = stores.iter().any(|(&(a, o), f)| {
                        a == aid
                            && o != off
                            && off < o + i64::from(f.size)
                            && o < off + i64::from(sz)
                    });
                    if overlaps {
                        bad_allocas.insert(aid);
                        continue;
                    }
                    stores.insert((aid, off), StoredField { val: *val, size: sz });
                }
            }
            _ => {}
        }
    }

    let promotable: HashSet<u32> = candidates.difference(&bad_allocas).copied().collect();
    if promotable.is_empty() {
        return;
    }

    // Verify every load from a promotable alloca has an exact compatible stored field.
    let mut unpromotable: HashSet<u32> = HashSet::new();
    for bb in &k.blocks {
        for ins in &bb.instrs {
            if let Op::Load { ptr, .. } = &ins.kind {
                if let Some(&(aid, off)) = ptr_map.get(ptr) {
                    if !promotable.contains(&aid) {
                        continue;
                    }
                    let ok = stores.get(&(aid, off)).is_some_and(|sf| {
                        let Some(val_ty) = k.values.get(sf.val as usize).map(|v| &v.ty) else {
                            return false;
                        };
                        let Some((lsz, _)) = layout(&ins.result_ty) else {
                            return false;
                        };
                        lsz == sf.size && forwardable_types(val_ty, &ins.result_ty)
                    });
                    if !ok {
                        unpromotable.insert(aid);
                    }
                }
            }
        }
    }
    let final_allocas: HashSet<u32> = promotable.difference(&unpromotable).copied().collect();
    if final_allocas.is_empty() {
        return;
    }

    // Replace every load from final_allocas with either direct substitution or pointer bitcast.
    let mut subst: HashMap<u32, u32> = HashMap::new();
    for bb in &mut k.blocks {
        let mut out = Vec::with_capacity(bb.instrs.len());
        for ins in bb.instrs.drain(..) {
            if let Op::Load { ptr, .. } = &ins.kind {
                if let (Some(res), Some(&(aid, off))) = (ins.result_id, ptr_map.get(ptr)) {
                    if final_allocas.contains(&aid) {
                        let sf = &stores[&(aid, off)];
                        let val_ty = &k.values[sf.val as usize].ty;
                        if *val_ty == ins.result_ty {
                            subst.insert(res, sf.val);
                            continue;
                        }
                        // Same address-space pointer bitcast (e.g., differently numbered struct names).
                        out.push(AirInstr {
                            result_id: Some(res),
                            result_ty: ins.result_ty.clone(),
                            kind: Op::Cast {
                                opcode: 11,
                                src: sf.val,
                            },
                        });
                        continue;
                    }
                }
            }
            out.push(ins);
        }
        bb.instrs = out;
    }
    substitute_values(&mut k.blocks, &subst);

    // Drop the dead alloca, its GEPs, bitcasts, stores, and lifetime markers.
    let dead_ptrs: HashSet<u32> = ptr_map
        .iter()
        .filter_map(|(&vid, &(aid, _))| final_allocas.contains(&aid).then_some(vid))
        .collect();
    for bb in &mut k.blocks {
        bb.instrs.retain(|ins| match &ins.kind {
            Op::Alloca { .. } => ins.result_id.is_none_or(|id| !final_allocas.contains(&id)),
            Op::Gep { .. } | Op::Cast { opcode: 11, .. } => {
                ins.result_id.is_none_or(|id| !dead_ptrs.contains(&id))
            }
            Op::Store { ptr, .. } => !dead_ptrs.contains(ptr),
            Op::Call {
                callee_name, args, ..
            } if callee_name.starts_with("llvm.lifetime.") => {
                !args.iter().any(|a| dead_ptrs.contains(a))
            }
            _ => true,
        });
    }
}

fn forwardable_types(src: &AirType, dst: &AirType) -> bool {
    if src == dst {
        return true;
    }
    matches!(
        (src, dst),
        (
            AirType::Pointer { addr_space: a, .. },
            AirType::Pointer { addr_space: b, .. }
        ) if a == b
    )
}

/// Remove unreferenced calls to pure intrinsics (e.g., `air.get_null_texture_2d`
/// after its owning `_MPSNDArrays` alloca was eliminated by SROA).
fn prune_dead_pure_instrs(k: &mut AirKernel) {
    for _ in 0..8 {
        let mut used: BTreeSet<u32> = BTreeSet::new();
        for bb in &k.blocks {
            for ins in &bb.instrs {
                used.extend(crate::provenance::operands(&ins.kind));
            }
        }
        let mut removed = false;
        for bb in &mut k.blocks {
            bb.instrs.retain(|ins| {
                let Some(id) = ins.result_id else {
                    return true;
                };
                if used.contains(&id) {
                    return true;
                }
                let pure = matches!(
                    &ins.kind,
                    Op::BinOp { .. }
                        | Op::FNeg { .. }
                        | Op::Freeze { .. }
                        | Op::Cast { .. }
                        | Op::Gep { .. }
                        | Op::ICmp { .. }
                        | Op::FCmp { .. }
                        | Op::Select { .. }
                        | Op::ExtractElement { .. }
                        | Op::InsertElement { .. }
                        | Op::ShuffleVector { .. }
                        | Op::ExtractValue { .. }
                        | Op::InsertValue { .. }
                ) || matches!(
                    &ins.kind,
                    Op::Call { callee_name, .. }
                        if callee_name.starts_with("air.get_null_")
                            || callee_name.starts_with("air.is_uniform")
                );
                if pure {
                    removed = true;
                    false
                } else {
                    true
                }
            });
        }
        if !removed {
            break;
        }
    }
}

/// Specialize an entry kernel: evaluate function constants and `_GLOBAL__sub_I_*`
/// constructors, inline module-internal helpers and caller-supplied linked
/// visible functions, fold constant branches/switches, prune unreachable blocks,
/// and SROA non-escaping initialization allocas.
pub(crate) fn specialize_kernel(
    bytes: &[u8],
    k: &mut AirKernel,
    fc_meta: &[FunctionConstant],
    fc_values: &[FunctionConstantValue<'_>],
    linked_functions: &[LinkedFunction<'_>],
) -> Result<(), String> {
    let local_funcs =
        parse_defined_functions(bytes).map_err(|e| format!("AIR helper parse error: {e}"))?;

    // Evaluate module constant globals and global constructors.
    let local_state = eval_const_globals(&k.values, &local_funcs, fc_meta, fc_values);
    fold_const_global_loads(&mut k.blocks, &mut k.values, &local_state);

    // Prepare local helper functions (pre-folded with the same module's const globals).
    let mut local_map: HashMap<String, PreparedCallee> = HashMap::new();
    for mut f in local_funcs {
        if f.name == k.name || f.name.starts_with("_GLOBAL__sub_I_") {
            continue;
        }
        fold_const_global_loads(&mut f.blocks, &mut f.values, &local_state);
        fold_and_prune(&mut f.blocks, &mut f.values);
        local_map.insert(
            f.name.clone(),
            PreparedCallee {
                func: f,
                same_module: true,
            },
        );
    }

    // Prepare linked visible functions (each evaluated with its own metadata & function constants).
    let mut linked_map: HashMap<String, PreparedCallee> = HashMap::new();
    for lf in linked_functions {
        let lf_md = parse_air_metadata(lf.bitcode)
            .map_err(|e| format!("linked AIR '{}' metadata error: {e}", lf.name))?;
        let lf_funcs = parse_defined_functions(lf.bitcode)
            .map_err(|e| format!("linked AIR '{}' parse error: {e}", lf.name))?;
        let mod_vals = lf_funcs
            .first()
            .map(|f| &f.values[..f.first_arg_val_id as usize])
            .unwrap_or(&[]);
        let lf_state = eval_const_globals(
            mod_vals,
            &lf_funcs,
            &lf_md.function_constants,
            lf.function_constants,
        );
        let want_sym = lf
            .symbol
            .filter(|s| !s.is_empty())
            .or_else(|| (!lf.name.is_empty()).then_some(lf.name));

        let mut matched_any = false;
        for mut f in lf_funcs {
            if f.name.starts_with("_GLOBAL__sub_I_")
                || f.name.contains("_stitching_traits_impl")
            {
                continue;
            }
            fold_const_global_loads(&mut f.blocks, &mut f.values, &lf_state);
            fold_and_prune(&mut f.blocks, &mut f.values);
            if want_sym.is_some_and(|s| s == f.name) {
                let key = if lf.name.is_empty() {
                    f.name.clone()
                } else {
                    lf.name.to_owned()
                };
                linked_map.insert(
                    key,
                    PreparedCallee {
                        func: f,
                        same_module: false,
                    },
                );
                matched_any = true;
            } else if lf.name.is_empty() {
                linked_map.insert(
                    f.name.clone(),
                    PreparedCallee {
                        func: f,
                        same_module: false,
                    },
                );
                matched_any = true;
            }
        }
        if !matched_any && !lf.name.is_empty() {
            return Err(format!(
                "linked function '{}' not found in provided bitcode",
                want_sym.unwrap_or(lf.name)
            ));
        }
    }

    // Fold before inlining so dead calls (e.g., unused gradient/format branches) are skipped.
    fold_and_prune(&mut k.blocks, &mut k.values);

    // Inline module-internal and linked calls until fixed point.
    const MAX_INLINES: usize = 256;
    let mut inlined = 0usize;
    loop {
        let mut found: Option<(usize, usize, String, bool)> = None;
        'scan: for (bb_idx, bb) in k.blocks.iter().enumerate() {
            for (i_idx, ins) in bb.instrs.iter().enumerate() {
                if let Op::Call { callee_name, .. } = &ins.kind {
                    if local_map.contains_key(callee_name) {
                        found = Some((bb_idx, i_idx, callee_name.clone(), true));
                        break 'scan;
                    }
                    let stripped = strip_visible_suffix(callee_name);
                    if linked_map.contains_key(stripped) {
                        found = Some((bb_idx, i_idx, stripped.to_owned(), false));
                        break 'scan;
                    }
                }
            }
        }
        let Some((bb_idx, i_idx, name, is_local)) = found else {
            break;
        };
        if inlined >= MAX_INLINES {
            return Err(format!(
                "AIR inline expansion limit ({MAX_INLINES}) exceeded at @{name}"
            ));
        }
        let callee = if is_local {
            &local_map[&name]
        } else {
            &linked_map[&name]
        };
        inline_call_site(k, bb_idx, i_idx, callee)?;
        inlined += 1;
        fold_and_prune(&mut k.blocks, &mut k.values);
    }

    // Run SROA on static initialization allocas, then final fold & dead cleanup.
    forward_static_allocas(k);
    fold_and_prune(&mut k.blocks, &mut k.values);
    prune_dead_pure_instrs(k);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evals_mps_ndarray_conv2d_ctors_if_present() {
        let path = "/System/Library/Frameworks/MetalPerformanceShaders.framework/Versions/A/Frameworks/MPSNDArray.framework/Versions/A/Resources/default.metallib";
        let Ok(lib_bytes) = std::fs::read(path) else {
            return;
        };
        let lib = crate::metallib::Metallib::parse(&lib_bytes).unwrap();
        let Some(entry) = lib.entry_by_name("ndArrayConvolution2D") else {
            return;
        };
        let md = parse_air_metadata(entry.bitcode).unwrap();
        let funcs = parse_defined_functions(entry.bitcode).unwrap();
        let mod_vals = &funcs[0].values[..funcs[0].first_arg_val_id as usize];

        // MPSNDArrayRefSize = 3 buffers (1 in dim0, 1 in dim1, 1 in dim2 => 0x00010101? or 3)
        // kMPSUserConstant: log2 tile sizes = 1,2,2,2,2, isGradient=0, isUnitStride=1, dataFormat=0 (NHWC), weightsFormat=0 (HWIO)
        let ref_size = 3u32.to_le_bytes();
        let user_const = 0x0000_0000u32.to_le_bytes();
        let fcs = [
            FunctionConstantValue {
                index: 122,
                data: &ref_size,
            },
            FunctionConstantValue {
                index: 124,
                data: &user_const,
            },
        ];
        let state = eval_const_globals(mod_vals, &funcs, &md.function_constants, &fcs);
        // %0 (__metal_implicit_attr_int_expr_0) and %16 (MPSNDArrayRefCount) should be 3.
        assert_eq!(state.bytes.get(&0).map(Vec::as_slice), Some(&3u32.to_le_bytes()[..]));
        assert_eq!(state.bytes.get(&16).map(Vec::as_slice), Some(&3u32.to_le_bytes()[..]));
        // %3..%6 (tile sizes = 1 << 0 = 1 when user_const == 0)
        for gid in [3u32, 4, 5, 6] {
            assert_eq!(
                state.bytes.get(&gid).map(Vec::as_slice),
                Some(&1u16.to_le_bytes()[..])
            );
        }
    }

    #[test]
    fn specializes_and_sroas_mps_ndarray_conv2d_if_present() {
        let path = "/System/Library/Frameworks/MetalPerformanceShaders.framework/Versions/A/Frameworks/MPSNDArray.framework/Versions/A/Resources/default.metallib";
        let Ok(lib_bytes) = std::fs::read(path) else {
            return;
        };
        let lib = crate::metallib::Metallib::parse(&lib_bytes).unwrap();
        let Some(entry) = lib.entry_by_name("ndArrayConvolution2D") else {
            return;
        };
        let md = parse_air_metadata(entry.bitcode).unwrap();
        let mut module = crate::parser::parse_air_module(entry.bitcode).unwrap();
        let k = module
            .kernels
            .iter_mut()
            .find(|k| k.name == "ndArrayConvolution2D")
            .unwrap();
        let orig_blocks = k.blocks.len();
        let ref_size = 3u32.to_le_bytes();
        let user_const = 0x0001_2490u32.to_le_bytes();
        let fcs = [
            FunctionConstantValue {
                index: 122,
                data: &ref_size,
            },
            FunctionConstantValue {
                index: 124,
                data: &user_const,
            },
        ];
        specialize_kernel(entry.bitcode, k, &md.function_constants, &fcs, &[]).unwrap();
        // Constant folding & dead-branch pruning dramatically reduces the 99-block CFG.
        assert!(k.blocks.len() < orig_blocks);
        // All module-internal _MPSNDArrays helper calls and air.is_uniform calls are gone.
        let remaining_calls: Vec<&str> = k
            .blocks
            .iter()
            .flat_map(|b| &b.instrs)
            .filter_map(|i| match &i.kind {
                Op::Call { callee_name, .. } => Some(callee_name.as_str()),
                _ => None,
            })
            .collect();
        assert!(!remaining_calls.iter().any(|n| n.contains("_MPSNDArrays")));
        assert!(!remaining_calls.iter().any(|n| n.starts_with("air.is_uniform")));
        assert!(!remaining_calls.iter().any(|n| *n == "llvm.assume"));
        // The static _MPSNDArrays alloca is eliminated by SROA once internal helpers are inlined
        // (only external .MTL_VISIBLE_FN_REF calls remain when no linked functions are supplied).
        assert!(remaining_calls
            .iter()
            .any(|n| n.ends_with(".MTL_VISIBLE_FN_REF")));
    }
}
