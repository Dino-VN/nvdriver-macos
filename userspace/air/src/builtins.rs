// SPDX-License-Identifier: MIT
//! AIR overloads from MSL 2.x-3.2, math_trig, math_vectors, vector_ops and smoke captures.
//! NIR names and arities follow Mesa src/compiler/nir/nir_opcodes.py.
use crate::{
    lower_air::{alu, bf16_to_f32, f32_to_bf16, shape, Result},
    nir_ffi::{NirBuilder, NirDef, Scalar, Stage},
    AirType,
};

fn imm_fp<'id>(b: &mut NirBuilder<'id>, bits: u32, val: f64) -> NirDef<'id> {
    match bits {
        32 => b.imm_float(val as f32),
        64 => b.imm_double(val),
        16 => {
            let f = b.imm_float(val as f32);
            b.convert(f, Scalar::Float, Scalar::Float, 16)
        }
        _ => b.imm_float(val as f32),
    }
}

fn coerce_u<'id>(b: &mut NirBuilder<'id>, x: NirDef<'id>, bits: u32) -> NirDef<'id> {
    if x.bits() == bits {
        x
    } else {
        b.convert(x, Scalar::Uint, Scalar::Uint, bits)
    }
}

fn clz_u<'id>(b: &mut NirBuilder<'id>, x: NirDef<'id>, dst_bits: u32) -> Result<NirDef<'id>> {
    let res32 = match x.bits() {
        32 => {
            let msb = alu(b, "ufind_msb", &[x])?;
            let last = b.imm_uint(31);
            alu(b, "isub", &[last, msb])?
        }
        64 => {
            let lo = alu(b, "unpack_64_2x32_split_x", &[x])?;
            let hi = alu(b, "unpack_64_2x32_split_y", &[x])?;
            let zero = b.imm_uint(0);
            let hi_zero = alu(b, "ieq", &[hi, zero])?;
            let last = b.imm_uint(31);
            let msb_hi = alu(b, "ufind_msb", &[hi])?;
            let msb_lo = alu(b, "ufind_msb", &[lo])?;
            let clz_hi = alu(b, "isub", &[last, msb_hi])?;
            let clz_lo = alu(b, "isub", &[last, msb_lo])?;
            let thirty_two = b.imm_uint(32);
            let lo_plus = alu(b, "iadd", &[clz_lo, thirty_two])?;
            alu(b, "bcsel", &[hi_zero, lo_plus, clz_hi])?
        }
        w @ (8 | 16) => {
            let x32 = b.convert(x, Scalar::Uint, Scalar::Uint, 32);
            let msb = alu(b, "ufind_msb", &[x32])?;
            let last = b.imm_uint(31);
            let clz32 = alu(b, "isub", &[last, msb])?;
            let pad = b.imm_uint(32 - w);
            alu(b, "isub", &[clz32, pad])?
        }
        _ => return Err("unsupported clz bit width".into()),
    };
    Ok(coerce_u(b, res32, dst_bits))
}

fn ctz_u<'id>(b: &mut NirBuilder<'id>, x: NirDef<'id>, dst_bits: u32) -> Result<NirDef<'id>> {
    let res32 = match x.bits() {
        32 => {
            let lsb = alu(b, "find_lsb", &[x])?;
            let zero = b.imm_uint(0);
            let empty = alu(b, "ieq", &[x, zero])?;
            let width = b.imm_uint(32);
            alu(b, "bcsel", &[empty, width, lsb])?
        }
        64 => {
            let lo = alu(b, "unpack_64_2x32_split_x", &[x])?;
            let hi = alu(b, "unpack_64_2x32_split_y", &[x])?;
            let zero = b.imm_uint(0);
            let lo_zero = alu(b, "ieq", &[lo, zero])?;
            let hi_zero = alu(b, "ieq", &[hi, zero])?;
            let lsb_lo = alu(b, "find_lsb", &[lo])?;
            let lsb_hi = alu(b, "find_lsb", &[hi])?;
            let thirty_two = b.imm_uint(32);
            let ctz_hi = alu(b, "bcsel", &[hi_zero, thirty_two, lsb_hi])?;
            let hi_plus = alu(b, "iadd", &[ctz_hi, thirty_two])?;
            alu(b, "bcsel", &[lo_zero, hi_plus, lsb_lo])?
        }
        w @ (8 | 16) => {
            let x32 = b.convert(x, Scalar::Uint, Scalar::Uint, 32);
            let lsb = alu(b, "find_lsb", &[x32])?;
            let zero = b.imm_uint(0);
            let empty = alu(b, "ieq", &[x32, zero])?;
            let width = b.imm_uint(w);
            alu(b, "bcsel", &[empty, width, lsb])?
        }
        _ => return Err("unsupported ctz bit width".into()),
    };
    Ok(coerce_u(b, res32, dst_bits))
}

fn popcount_u<'id>(b: &mut NirBuilder<'id>, x: NirDef<'id>, dst_bits: u32) -> Result<NirDef<'id>> {
    let res32 = match x.bits() {
        32 => alu(b, "bit_count", &[x])?,
        64 => {
            let lo = alu(b, "unpack_64_2x32_split_x", &[x])?;
            let hi = alu(b, "unpack_64_2x32_split_y", &[x])?;
            let c_lo = alu(b, "bit_count", &[lo])?;
            let c_hi = alu(b, "bit_count", &[hi])?;
            alu(b, "iadd", &[c_lo, c_hi])?
        }
        8 | 16 => {
            let x32 = b.convert(x, Scalar::Uint, Scalar::Uint, 32);
            alu(b, "bit_count", &[x32])?
        }
        _ => return Err("unsupported popcount bit width".into()),
    };
    Ok(coerce_u(b, res32, dst_bits))
}

fn reverse_bits_u<'id>(b: &mut NirBuilder<'id>, x: NirDef<'id>) -> Result<NirDef<'id>> {
    match x.bits() {
        32 => alu(b, "bitfield_reverse", &[x]),
        64 => {
            let lo = alu(b, "unpack_64_2x32_split_x", &[x])?;
            let hi = alu(b, "unpack_64_2x32_split_y", &[x])?;
            let r_hi = alu(b, "bitfield_reverse", &[hi])?;
            let r_lo = alu(b, "bitfield_reverse", &[lo])?;
            alu(b, "pack_64_2x32_split", &[r_hi, r_lo])
        }
        w @ (8 | 16) => {
            let x32 = b.convert(x, Scalar::Uint, Scalar::Uint, 32);
            let rev = alu(b, "bitfield_reverse", &[x32])?;
            let sh = b.imm_uint(32 - w);
            let shifted = alu(b, "ushr", &[rev, sh])?;
            Ok(b.convert(shifted, Scalar::Uint, Scalar::Uint, w))
        }
        _ => Err("unsupported reverse_bits bit width".into()),
    }
}

fn extract_bits<'id>(
    b: &mut NirBuilder<'id>,
    base: NirDef<'id>,
    offset: NirDef<'id>,
    count: NirDef<'id>,
    signed: bool,
) -> Result<NirDef<'id>> {
    let off32 = coerce_u(b, offset, 32);
    let cnt32 = coerce_u(b, count, 32);
    let op = if signed {
        "ibitfield_extract"
    } else {
        "ubitfield_extract"
    };
    match base.bits() {
        32 => alu(b, op, &[base, off32, cnt32]),
        w @ (8 | 16) => {
            let sc = if signed { Scalar::Int } else { Scalar::Uint };
            let wide = b.convert(base, sc, sc, 32);
            let res = alu(b, op, &[wide, off32, cnt32])?;
            Ok(b.convert(res, Scalar::Uint, Scalar::Uint, w))
        }
        64 => {
            let zero32 = b.imm_uint(0);
            let is_zero = alu(b, "ieq", &[cnt32, zero32])?;
            let sixty_four = b.imm_uint(64);
            let off_plus_cnt = alu(b, "iadd", &[off32, cnt32])?;
            let shl_amt = alu(b, "isub", &[sixty_four, off_plus_cnt])?;
            let shr_amt = alu(b, "isub", &[sixty_four, cnt32])?;
            let shifted = alu(b, "ishl", &[base, shl_amt])?;
            let extracted = alu(b, if signed { "ishr" } else { "ushr" }, &[shifted, shr_amt])?;
            let zero64 = b.imm_uint64(0);
            alu(b, "bcsel", &[is_zero, zero64, extracted])
        }
        _ => Err("unsupported extract_bits bit width".into()),
    }
}

fn insert_bits<'id>(
    b: &mut NirBuilder<'id>,
    base: NirDef<'id>,
    insert: NirDef<'id>,
    offset: NirDef<'id>,
    count: NirDef<'id>,
) -> Result<NirDef<'id>> {
    let off32 = coerce_u(b, offset, 32);
    let cnt32 = coerce_u(b, count, 32);
    match base.bits() {
        32 => alu(b, "bitfield_insert", &[base, insert, off32, cnt32]),
        w @ (8 | 16) => {
            let b32 = b.convert(base, Scalar::Uint, Scalar::Uint, 32);
            let i32_v = b.convert(insert, Scalar::Uint, Scalar::Uint, 32);
            let res = alu(b, "bitfield_insert", &[b32, i32_v, off32, cnt32])?;
            Ok(b.convert(res, Scalar::Uint, Scalar::Uint, w))
        }
        64 => {
            let zero32 = b.imm_uint(0);
            let sixty_four = b.imm_uint(64);
            let is_zero = alu(b, "ieq", &[cnt32, zero32])?;
            let is_full = alu(b, "uge", &[cnt32, sixty_four])?;
            let one64 = b.imm_uint64(1);
            let all_ones = b.imm_uint64(u64::MAX);
            let sh1 = alu(b, "ishl", &[one64, cnt32])?;
            let mask_part = alu(b, "isub", &[sh1, one64])?;
            let mask_raw = alu(b, "bcsel", &[is_full, all_ones, mask_part])?;
            let mask = alu(b, "ishl", &[mask_raw, off32])?;
            let inv_mask = alu(b, "inot", &[mask])?;
            let kept = alu(b, "iand", &[base, inv_mask])?;
            let shifted_ins = alu(b, "ishl", &[insert, off32])?;
            let masked_ins = alu(b, "iand", &[shifted_ins, mask])?;
            let merged = alu(b, "ior", &[kept, masked_ins])?;
            alu(b, "bcsel", &[is_zero, base, merged])
        }
        _ => Err("unsupported insert_bits bit width".into()),
    }
}

fn funnel_shift<'id>(
    b: &mut NirBuilder<'id>,
    hi: NirDef<'id>,
    lo: NirDef<'id>,
    shift: NirDef<'id>,
    left: bool,
) -> Result<NirDef<'id>> {
    let bs = hi.bits();
    let mask = b.imm_uint(bs - 1);
    let sh32 = coerce_u(b, shift, 32);
    let sh = alu(b, "iand", &[sh32, mask])?;
    let zero = b.imm_uint(0);
    let is_zero = alu(b, "ieq", &[sh, zero])?;
    let width = b.imm_uint(bs);
    let inv = alu(b, "isub", &[width, sh])?;
    if left {
        let a = alu(b, "ishl", &[hi, sh])?;
        let d = alu(b, "ushr", &[lo, inv])?;
        let combined = alu(b, "ior", &[a, d])?;
        alu(b, "bcsel", &[is_zero, hi, combined])
    } else {
        let a = alu(b, "ushr", &[lo, sh])?;
        let d = alu(b, "ishl", &[hi, inv])?;
        let combined = alu(b, "ior", &[a, d])?;
        alu(b, "bcsel", &[is_zero, lo, combined])
    }
}

fn with_f32_if_f16<'id>(
    b: &mut NirBuilder<'id>,
    x: NirDef<'id>,
    f: impl FnOnce(&mut NirBuilder<'id>, NirDef<'id>) -> Result<NirDef<'id>>,
) -> Result<NirDef<'id>> {
    if x.bits() == 16 {
        let x32 = b.convert(x, Scalar::Float, Scalar::Float, 32);
        let r32 = f(b, x32)?;
        Ok(b.convert(r32, Scalar::Float, Scalar::Float, 16))
    } else {
        f(b, x)
    }
}

pub(crate) fn math<'id>(
    b: &mut NirBuilder<'id>,
    name: &str,
    ty: &AirType,
    raw_args: &[NirDef<'id>],
    arg_tys: &[&AirType],
) -> Result<NirDef<'id>> {
    let bad = || format!("unsupported AIR intrinsic or operands @{name}");
    let (bits, c) = shape(ty)?;
    let float = ty.is_float_or_float_vec();
    let dst_bf16 = ty.is_bfloat_or_bfloat_vec();

    if let Some(llvm_op) = name.strip_prefix("llvm.") {
        let base = llvm_op.split('.').next().unwrap_or_default();
        match (base, raw_args) {
            ("expect", [x, _]) => return Ok(*x),
            ("umax", [x, y]) => return alu(b, "umax", &[*x, *y]),
            ("umin", [x, y]) => return alu(b, "umin", &[*x, *y]),
            ("smax", [x, y]) => return alu(b, "imax", &[*x, *y]),
            ("smin", [x, y]) => return alu(b, "imin", &[*x, *y]),
            ("abs", [x, _]) => return alu(b, "iabs", &[*x]),
            ("ctpop", [x]) => return popcount_u(b, *x, bits),
            ("bitreverse", [x]) => return reverse_bits_u(b, *x),
            ("ctlz", [x, _]) if !float => return clz_u(b, *x, bits),
            ("cttz", [x, _]) if !float => return ctz_u(b, *x, bits),
            ("fshl", [hi, lo, sh]) if !float => return funnel_shift(b, *hi, *lo, *sh, true),
            ("fshr", [hi, lo, sh]) if !float => return funnel_shift(b, *hi, *lo, *sh, false),
            _ if llvm_op.starts_with("uadd.sat.") => {
                let [x, y] = raw_args else { return Err(bad()) };
                return alu(b, "uadd_sat", &[*x, *y]);
            }
            _ if llvm_op.starts_with("sadd.sat.") => {
                let [x, y] = raw_args else { return Err(bad()) };
                return alu(b, "iadd_sat", &[*x, *y]);
            }
            _ if llvm_op.starts_with("usub.sat.") => {
                let [x, y] = raw_args else { return Err(bad()) };
                return alu(b, "usub_sat", &[*x, *y]);
            }
            _ if llvm_op.starts_with("ssub.sat.") => {
                let [x, y] = raw_args else { return Err(bad()) };
                return alu(b, "isub_sat", &[*x, *y]);
            }
            _ => {}
        }
    }

    let (_, suffix) = name.split_once('.').ok_or_else(bad)?;
    let (op, overload) = suffix.split_once('.').ok_or_else(bad)?;
    let op = crate::preflight::math_op(op);

    // Handle air.convert.* before general BF16 promotion so we can classify
    // both source and destination BF16 types precisely.
    if op == "convert" {
        let [raw_src] = raw_args else { return Err(bad()) };
        let src_bf16 = arg_tys
            .first()
            .is_some_and(|t| t.is_bfloat_or_bfloat_vec())
            || overload.ends_with(".bf16")
            || overload.contains(".bf16.");
        let src = if src_bf16 {
            bf16_to_f32(b, *raw_src)?
        } else {
            *raw_src
        };
        let mut tokens = overload.split('.');
        let scalar = |s| match s {
            Some("u") => Ok(Scalar::Uint),
            Some("s") => Ok(Scalar::Int),
            Some("f") => Ok(Scalar::Float),
            _ => Err(bad()),
        };
        let to = scalar(tokens.next())?;
        let from = scalar(tokens.nth(1))?;
        let work_dst_bits = if dst_bf16 { 32 } else { bits };
        if src.components() != c
            || (bits == 1 && to != Scalar::Uint)
            || (src.bits() == 1 && from != Scalar::Uint)
            || (to == Scalar::Float) != float
            || (from == Scalar::Float && src.bits() < 16)
        {
            return Err(bad());
        }
        let from = if src.bits() == 1 { Scalar::Bool } else { from };
        let to_eff = if bits == 1 { Scalar::Bool } else { to };
        let mut res = if from == to_eff && src.bits() == work_dst_bits {
            src
        } else {
            b.convert(src, from, to_eff, work_dst_bits)
        };
        if overload.contains(".sat.") && to == Scalar::Float {
            res = alu(b, "fsat", &[res])?;
        }
        return if dst_bf16 { f32_to_bf16(b, res) } else { Ok(res) };
    }

    // Upcast any bfloat16 operands to float32 before running float intrinsics;
    // downcast the result back to bfloat16 at the end if dst_bf16 is true.
    let mut promoted = Vec::with_capacity(raw_args.len());
    for (&v, aty) in raw_args.iter().zip(arg_tys.iter()) {
        if aty.is_bfloat_or_bfloat_vec() && v.bits() == 16 {
            promoted.push(bf16_to_f32(b, v)?);
        } else {
            promoted.push(v);
        }
    }
    let args = promoted.as_slice();
    let work_bits = if dst_bf16 { 32 } else { bits };

    let finish = |b: &mut NirBuilder<'id>, r: NirDef<'id>| -> Result<NirDef<'id>> {
        if dst_bf16 && r.bits() == 32 {
            f32_to_bf16(b, r)
        } else {
            Ok(r)
        }
    };

    let unsigned = overload.starts_with("u.") || overload == "u";
    let (min, max) = if float {
        ("fmin", "fmax")
    } else if unsigned {
        ("umin", "umax")
    } else {
        ("imin", "imax")
    };

    if matches!(op, "any" | "all") {
        let [x] = args else { return Err(bad()) };
        if (bits, c) != (1, 1) || x.bits() != 1 || !(2..=4).contains(&x.components()) {
            return Err(bad());
        }
        let mut result = b.channel(*x, 0);
        for i in 1..x.components() {
            let lane = b.channel(*x, i);
            result = alu(b, if op == "all" { "iand" } else { "ior" }, &[result, lane])?;
        }
        return Ok(result);
    }
    if matches!(op, "isnan" | "isinf" | "isfinite" | "isnormal") {
        let [x] = args else { return Err(bad()) };
        if bits != 1 || x.components() != c {
            return Err(bad());
        }
        let (sign, inf, min_normal) = match x.bits() {
            16 => (0x8000, 0x7c00, 0x0400),
            32 => (0x80000000, 0x7f800000, 0x00800000),
            64 => (1u64 << 63, 0x7ff0000000000000, 1u64 << 52),
            _ => return Err(bad()),
        };
        let mask = b.imm_raw(x.bits(), &[sign - 1]);
        let raw = b.bitcast(*x, x.bits());
        let mag = alu(b, "iand", &[raw, mask])?;
        let inf = b.imm_raw(x.bits(), &[inf]);
        return match op {
            "isnan" => alu(b, "ult", &[inf, mag]),
            "isinf" => alu(b, "ieq", &[mag, inf]),
            "isfinite" => alu(b, "ult", &[mag, inf]),
            _ => {
                let min = b.imm_raw(x.bits(), &[min_normal]);
                let normal = alu(b, "uge", &[mag, min])?;
                let finite = alu(b, "ult", &[mag, inf])?;
                alu(b, "iand", &[finite, normal])
            }
        };
    }
    if matches!(op, "pack" | "unpack") {
        let [x] = args else { return Err(bad()) };
        let (fmt, width, lanes) = crate::preflight::pack_format(overload).ok_or_else(bad)?;
        let fp = (width, lanes);
        let word = (32, 1);
        let (input, output) = if op == "pack" { (fp, word) } else { (word, fp) };
        if (x.bits(), x.components()) != input || (bits, c) != output {
            return Err(bad());
        }
        let widen_or_narrow = |b: &mut NirBuilder<'id>, v: NirDef<'id>, bits| {
            if v.bits() == bits {
                v
            } else {
                b.convert(v, Scalar::Float, Scalar::Float, bits)
            }
        };
        let src = widen_or_narrow(b, *x, 32);
        let result = alu(b, &format!("{op}_{fmt}"), &[src])?;
        return Ok(widen_or_narrow(b, result, bits));
    }
    if op == "select" {
        let [no, yes, cond] = args else {
            return Err(bad());
        };
        if cond.bits() != 1 || !matches!(cond.components(), n if n == 1 || n == c) {
            return Err(bad());
        }
        let r = alu(b, "bcsel", &[*cond, *yes, *no])?;
        return finish(b, r);
    }
    if matches!(op, "clz" | "ctz") {
        let x = *args.first().ok_or_else(bad)?;
        if float || x.components() != c {
            return Err(bad());
        }
        return if op == "clz" {
            clz_u(b, x, bits)
        } else {
            ctz_u(b, x, bits)
        };
    }
    if op == "popcount" {
        let [x] = args else { return Err(bad()) };
        if float || x.components() != c {
            return Err(bad());
        }
        return popcount_u(b, *x, bits);
    }
    if op == "reverse_bits" {
        let [x] = args else { return Err(bad()) };
        if float || x.components() != c || x.bits() != bits {
            return Err(bad());
        }
        return reverse_bits_u(b, *x);
    }
    if op == "extract_bits" {
        let [base, off, cnt] = args else {
            return Err(bad());
        };
        if float || base.bits() != bits || base.components() != c {
            return Err(bad());
        }
        return extract_bits(b, *base, *off, *cnt, !unsigned);
    }
    if op == "insert_bits" {
        let [base, ins, off, cnt] = args else {
            return Err(bad());
        };
        if float || base.bits() != bits || ins.bits() != bits || base.components() != c {
            return Err(bad());
        }
        return insert_bits(b, *base, *ins, *off, *cnt);
    }
    if op == "rotate" {
        let [v, sh] = args else { return Err(bad()) };
        if float || v.bits() != bits || v.components() != c {
            return Err(bad());
        }
        return funnel_shift(b, *v, *v, *sh, true);
    }
    if op == "ldexp" {
        let [x, e] = args else { return Err(bad()) };
        if !float || x.bits() != work_bits || x.components() != c {
            return Err(bad());
        }
        let ef = b.convert(*e, Scalar::Int, Scalar::Float, work_bits);
        let scale = alu(b, "fexp2", &[ef])?;
        let r = alu(b, "fmul", &[*x, scale])?;
        return finish(b, r);
    }
    if matches!(op, "length" | "distance" | "dot") {
        if !float
            || c != 1
            || args
                .iter()
                .any(|v| v.bits() != work_bits || v.components() != args[0].components())
        {
            return Err(bad());
        }
        let (x, y) = match (op, args) {
            ("length", [x]) => (*x, *x),
            ("distance", [x, y]) => {
                let d = alu(b, "fsub", &[*x, *y])?;
                (d, d)
            }
            ("dot", [x, y]) => (*x, *y),
            _ => return Err(bad()),
        };
        if op != "dot" && x.components() == 1 {
            let r = alu(b, "fabs", &[x])?;
            return finish(b, r);
        }
        let dot = match x.components() {
            1 => "fmul",
            2 => "fdot2",
            3 => "fdot3",
            4 => "fdot4",
            _ => return Err(bad()),
        };
        let d = alu(b, dot, &[x, y])?;
        let r = if op == "dot" { d } else { alu(b, "fsqrt", &[d])? };
        return finish(b, r);
    }

    // Mesa nir_builder.c broadcasts a scalar edge, bound or mix weight.
    for (i, v) in args.iter().enumerate() {
        let scalar = matches!(
            (op, i),
            ("step", 0) | ("smoothstep", 0 | 1) | ("clamp" | "fclamp", 1 | 2) | ("mix", 2)
        );
        if v.bits() != work_bits || (v.components() != c && !(scalar && v.components() == 1)) {
            return Err(bad());
        }
    }

    let r = match (op, args) {
        ("clamp" | "fclamp", [v, lo, hi]) if float || op == "clamp" => {
            let x = alu(b, max, &[*v, *lo])?;
            alu(b, min, &[x, *hi])?
        }
        ("saturate", _) if float => alu(b, "fsat", args)?,
        ("mix", _) if float => alu(b, "flrp", args)?,
        ("step", [edge, x]) if float => {
            let pred = alu(b, "fge", &[*x, *edge])?;
            b.convert(pred, Scalar::Bool, Scalar::Float, work_bits)
        }
        ("smoothstep", [lo, hi, x]) if float => b.smoothstep(*lo, *hi, *x),
        ("cross", [x, y]) if float && c == 3 => b.cross3(*x, *y),
        ("normalize", [x]) if float => b.normalize(*x),
        ("atan2", [y, x]) if float => b.atan2(*y, *x),
        ("atan", [x]) if float => {
            let one = imm_fp(b, work_bits, 1.0);
            b.atan2(*x, one)
        }
        ("asin", [x]) if float => with_f32_if_f16(b, *x, |b, v| {
            let one = imm_fp(b, v.bits(), 1.0);
            let zero = imm_fp(b, v.bits(), 0.0);
            let x2 = alu(b, "fmul", &[v, v])?;
            let rem = alu(b, "fsub", &[one, x2])?;
            let clamped = alu(b, "fmax", &[rem, zero])?;
            let sq = alu(b, "fsqrt", &[clamped])?;
            Ok(b.atan2(v, sq))
        })?,
        ("acos", [x]) if float => with_f32_if_f16(b, *x, |b, v| {
            let one = imm_fp(b, v.bits(), 1.0);
            let zero = imm_fp(b, v.bits(), 0.0);
            let x2 = alu(b, "fmul", &[v, v])?;
            let rem = alu(b, "fsub", &[one, x2])?;
            let clamped = alu(b, "fmax", &[rem, zero])?;
            let sq = alu(b, "fsqrt", &[clamped])?;
            Ok(b.atan2(sq, v))
        })?,
        ("tan", [v]) if float => {
            let s = alu(b, "fsin", &[*v])?;
            let co = alu(b, "fcos", &[*v])?;
            alu(b, "fdiv", &[s, co])?
        }
        ("sinh", [v]) if float => with_f32_if_f16(b, *v, |b, x| {
            let log2e = imm_fp(b, x.bits(), std::f64::consts::LOG2_E);
            let half = imm_fp(b, x.bits(), 0.5);
            let pos = alu(b, "fmul", &[x, log2e])?;
            let neg = alu(b, "fneg", &[pos])?;
            let ep = alu(b, "fexp2", &[pos])?;
            let em = alu(b, "fexp2", &[neg])?;
            let diff = alu(b, "fsub", &[ep, em])?;
            alu(b, "fmul", &[diff, half])
        })?,
        ("cosh", [v]) if float => with_f32_if_f16(b, *v, |b, x| {
            let log2e = imm_fp(b, x.bits(), std::f64::consts::LOG2_E);
            let half = imm_fp(b, x.bits(), 0.5);
            let pos = alu(b, "fmul", &[x, log2e])?;
            let neg = alu(b, "fneg", &[pos])?;
            let ep = alu(b, "fexp2", &[pos])?;
            let em = alu(b, "fexp2", &[neg])?;
            let sum = alu(b, "fadd", &[ep, em])?;
            alu(b, "fmul", &[sum, half])
        })?,
        ("tanh", [v]) if float => with_f32_if_f16(b, *v, |b, xf| {
            let lo = imm_fp(b, xf.bits(), -10.0);
            let hi = imm_fp(b, xf.bits(), 10.0);
            let hi_clamped = alu(b, "fmax", &[xf, lo])?;
            let clamped = alu(b, "fmin", &[hi_clamped, hi])?;
            let two_log2e = imm_fp(b, xf.bits(), 2.0 * std::f64::consts::LOG2_E);
            let scaled = alu(b, "fmul", &[clamped, two_log2e])?;
            let e2x = alu(b, "fexp2", &[scaled])?;
            let one = imm_fp(b, xf.bits(), 1.0);
            let num = alu(b, "fsub", &[e2x, one])?;
            let den = alu(b, "fadd", &[e2x, one])?;
            alu(b, "fdiv", &[num, den])
        })?,
        ("asinh", [v]) if float => with_f32_if_f16(b, *v, |b, x| {
            let ax = alu(b, "fabs", &[x])?;
            let one = imm_fp(b, x.bits(), 1.0);
            let sq_arg = alu(b, "ffma", &[ax, ax, one])?;
            let sq = alu(b, "fsqrt", &[sq_arg])?;
            let sum = alu(b, "fadd", &[ax, sq])?;
            let l2 = alu(b, "flog2", &[sum])?;
            let ln2 = imm_fp(b, x.bits(), std::f64::consts::LN_2);
            let ln = alu(b, "fmul", &[l2, ln2])?;
            let zero = imm_fp(b, x.bits(), 0.0);
            let is_neg = alu(b, "flt", &[x, zero])?;
            let neg_ln = alu(b, "fneg", &[ln])?;
            alu(b, "bcsel", &[is_neg, neg_ln, ln])
        })?,
        ("acosh", [v]) if float => with_f32_if_f16(b, *v, |b, x| {
            let one = imm_fp(b, x.bits(), 1.0);
            let zero = imm_fp(b, x.bits(), 0.0);
            let x2 = alu(b, "fmul", &[x, x])?;
            let sub1 = alu(b, "fsub", &[x2, one])?;
            let diff = alu(b, "fmax", &[sub1, zero])?;
            let sq = alu(b, "fsqrt", &[diff])?;
            let sum = alu(b, "fadd", &[x, sq])?;
            let l2 = alu(b, "flog2", &[sum])?;
            let ln2 = imm_fp(b, x.bits(), std::f64::consts::LN_2);
            alu(b, "fmul", &[l2, ln2])
        })?,
        ("atanh", [v]) if float => with_f32_if_f16(b, *v, |b, x| {
            let one = imm_fp(b, x.bits(), 1.0);
            let num = alu(b, "fadd", &[one, x])?;
            let den = alu(b, "fsub", &[one, x])?;
            let ratio = alu(b, "fdiv", &[num, den])?;
            let l2 = alu(b, "flog2", &[ratio])?;
            let half_ln2 = imm_fp(b, x.bits(), 0.5 * std::f64::consts::LN_2);
            alu(b, "fmul", &[l2, half_ln2])
        })?,
        ("erf", [v]) if float => with_f32_if_f16(b, *v, |b, x| {
            // Abramowitz & Stegun 7.1.26 (max error <= 1.5e-7 in f32).
            let ax = alu(b, "fabs", &[x])?;
            let p = imm_fp(b, x.bits(), 0.3275911);
            let one = imm_fp(b, x.bits(), 1.0);
            let denom = alu(b, "ffma", &[p, ax, one])?;
            let t = alu(b, "frcp", &[denom])?;
            let a5 = imm_fp(b, x.bits(), 1.061405429);
            let a4 = imm_fp(b, x.bits(), -1.453152027);
            let a3 = imm_fp(b, x.bits(), 1.421413741);
            let a2 = imm_fp(b, x.bits(), -0.284496736);
            let a1 = imm_fp(b, x.bits(), 0.254829592);
            let poly = alu(b, "ffma", &[a5, t, a4])?;
            let poly = alu(b, "ffma", &[poly, t, a3])?;
            let poly = alu(b, "ffma", &[poly, t, a2])?;
            let poly = alu(b, "ffma", &[poly, t, a1])?;
            let poly = alu(b, "fmul", &[poly, t])?;
            let ax2 = alu(b, "fmul", &[ax, ax])?;
            let neg_x2 = alu(b, "fneg", &[ax2])?;
            let log2e = imm_fp(b, x.bits(), std::f64::consts::LOG2_E);
            let exp_arg = alu(b, "fmul", &[neg_x2, log2e])?;
            let exp_term = alu(b, "fexp2", &[exp_arg])?;
            let prod = alu(b, "fmul", &[poly, exp_term])?;
            let erf_abs = alu(b, "fsub", &[one, prod])?;
            let zero = imm_fp(b, x.bits(), 0.0);
            let is_neg = alu(b, "flt", &[x, zero])?;
            let neg_erf = alu(b, "fneg", &[erf_abs])?;
            alu(b, "bcsel", &[is_neg, neg_erf, erf_abs])
        })?,
        ("exp", [v]) if float => {
            let log2e = imm_fp(b, work_bits, std::f64::consts::LOG2_E);
            let scaled = alu(b, "fmul", &[*v, log2e])?;
            alu(b, "fexp2", &[scaled])?
        }
        ("exp10", [v]) if float => {
            let log2_10 = imm_fp(b, work_bits, std::f64::consts::LOG2_10);
            let scaled = alu(b, "fmul", &[*v, log2_10])?;
            alu(b, "fexp2", &[scaled])?
        }
        ("log", [v]) if float => {
            let l2 = alu(b, "flog2", &[*v])?;
            let ln2 = imm_fp(b, work_bits, std::f64::consts::LN_2);
            alu(b, "fmul", &[l2, ln2])?
        }
        ("log10", [v]) if float => {
            let l2 = alu(b, "flog2", &[*v])?;
            let log10_2 = imm_fp(b, work_bits, std::f64::consts::LOG10_2);
            alu(b, "fmul", &[l2, log10_2])?
        }
        ("divide", [a, d]) if float => alu(b, "fdiv", &[*a, *d])?,
        ("recip", [x]) if float => alu(b, "frcp", &[*x])?,
        ("fmod", [x, y]) if float => {
            let div = alu(b, "fdiv", &[*x, *y])?;
            let q = alu(b, "ftrunc", &[div])?;
            let prod = alu(b, "fmul", &[*y, q])?;
            alu(b, "fsub", &[*x, prod])?
        }
        ("copysign", [x, y]) if float => {
            let sign_bit: u64 = match work_bits {
                16 => 0x8000,
                32 => 0x8000_0000,
                64 => 1u64 << 63,
                _ => return Err(bad()),
            };
            let sm = b.imm_raw(work_bits, &[sign_bit]);
            let mm = b.imm_raw(work_bits, &[!sign_bit]);
            let mag = alu(b, "iand", &[*x, mm])?;
            let sgn = alu(b, "iand", &[*y, sm])?;
            alu(b, "ior", &[mag, sgn])?
        }
        ("sign", _) if float => alu(b, "fsign", args)?,
        ("fract", _) if float => alu(b, "ffract", args)?,
        ("floor", _) if float => alu(b, "ffloor", args)?,
        ("ceil", _) if float => alu(b, "fceil", args)?,
        ("trunc", _) if float => alu(b, "ftrunc", args)?,
        ("rint" | "round", _) if float => alu(b, "fround_even", args)?,
        ("exp2", _) if float => alu(b, "fexp2", args)?,
        ("log2", _) if float => alu(b, "flog2", args)?,
        ("pow" | "powr", _) if float => alu(b, "fpow", args)?,
        ("mad", [x, y, z]) if float => {
            let product = alu(b, "fmul", &[*x, *y])?;
            alu(b, "fadd", &[product, *z])?
        }
        ("mad" | "mad24", [x, y, z]) if !float => {
            let product = alu(b, "imul", &[*x, *y])?;
            alu(b, "iadd", &[product, *z])?
        }
        ("mul24", [x, y]) if !float => alu(b, "imul", &[*x, *y])?,
        ("mulhi" | "mul_hi", [x, y]) if !float => {
            alu(b, if unsigned { "umul_high" } else { "imul_high" }, &[*x, *y])?
        }
        ("addsat" | "add_sat", [x, y]) if !float => {
            alu(b, if unsigned { "uadd_sat" } else { "iadd_sat" }, &[*x, *y])?
        }
        ("subsat" | "sub_sat", [x, y]) if !float => {
            alu(b, if unsigned { "usub_sat" } else { "isub_sat" }, &[*x, *y])?
        }
        ("fmin3" | "fmax3", [x, y, z]) if float => {
            let op = if op == "fmax3" { max } else { min };
            let pair = alu(b, op, &[*x, *y])?;
            alu(b, op, &[pair, *z])?
        }
        ("fmedian3", [a, x, z]) if float => {
            let lo = alu(b, "fmin", &[*a, *x])?;
            let hi = alu(b, "fmax", &[*a, *x])?;
            let mid = alu(b, "fmin", &[hi, *z])?;
            alu(b, "fmax", &[lo, mid])?
        }
        ("min", _) => alu(b, min, args)?,
        ("max", _) => alu(b, max, args)?,
        ("fmin" | "minnum", _) if float => alu(b, min, args)?,
        ("fmax" | "maxnum", _) if float => alu(b, max, args)?,
        ("abs" | "fabs", _) if float => alu(b, "fabs", args)?,
        ("abs", [x]) if unsigned => *x,
        ("abs", _) => alu(b, "iabs", args)?,
        // LLVM LangRef permits fusion for llvm.fmuladd (RenderBox vertices).
        ("fma" | "fmuladd", [_, _, _]) if float => alu(b, "ffma", args)?,
        ("sin", _) if float => alu(b, "fsin", args)?,
        ("cos", _) if float => alu(b, "fcos", args)?,
        ("sqrt", _) if float => alu(b, "fsqrt", args)?,
        ("rsqrt", _) if float => alu(b, "frsq", args)?,
        ("dfdx" | "dfdy" | "fwidth", [x])
            if b.stage() == Stage::Fragment && float && matches!(work_bits, 16 | 32) =>
        {
            if op == "dfdx" {
                b.ddx(*x)
            } else if op == "dfdy" {
                b.ddy(*x)
            } else {
                let dx = b.ddx(*x);
                let dy = b.ddy(*x);
                let ax = alu(b, "fabs", &[dx])?;
                let ay = alu(b, "fabs", &[dy])?;
                alu(b, "fadd", &[ax, ay])?
            }
        }
        _ => return Err(bad()),
    };
    finish(b, r)
}
