// SPDX-License-Identifier: MIT
//! AIR overloads from the math_trig, math_vectors, vector_ops and tools/builtin_smoke.metal captures.
//! NIR names and arities follow Mesa src/compiler/nir/nir_opcodes.py.
use crate::{
    lower_air::{alu, shape, Result},
    nir_ffi::{NirBuilder, NirDef, Scalar, Stage},
    AirType,
};

pub(crate) fn math<'id>(
    b: &mut NirBuilder<'id>,
    name: &str,
    ty: &AirType,
    args: &[NirDef<'id>],
) -> Result<NirDef<'id>> {
    let bad = || format!("unsupported AIR intrinsic or operands @{name}");
    let (bits, c) = shape(ty)?;
    let float = ty.is_float_or_float_vec();
    if let Some(llvm_op) = name.strip_prefix("llvm.") {
        let base = llvm_op.split('.').next().unwrap_or_default();
        match (base, args) {
            ("expect", [x, _]) => return Ok(*x),
            ("umax", [x, y]) => return alu(b, "umax", &[*x, *y]),
            ("umin", [x, y]) => return alu(b, "umin", &[*x, *y]),
            ("smax", [x, y]) => return alu(b, "imax", &[*x, *y]),
            ("smin", [x, y]) => return alu(b, "imin", &[*x, *y]),
            ("abs", [x, _]) => return alu(b, "iabs", &[*x]),
            ("ctpop", [x]) => return alu(b, "bit_count", &[*x]),
            ("bitreverse", [x]) => return alu(b, "bitfield_reverse", &[*x]),
            ("ctlz" | "cttz", [x, _]) if !float && bits == 32 => {
                let n = alu(
                    b,
                    if base == "ctlz" {
                        "ufind_msb"
                    } else {
                        "find_lsb"
                    },
                    &[*x],
                )?;
                if base == "ctlz" {
                    let last = b.imm_uint(31);
                    return alu(b, "isub", &[last, n]);
                }
                let zero = b.imm_uint(0);
                let empty = alu(b, "ieq", &[*x, zero])?;
                let width = b.imm_uint(32);
                return alu(b, "bcsel", &[empty, width, n]);
            }
            _ => {}
        }
    }
    let (_, suffix) = name.split_once('.').ok_or_else(bad)?;
    let (op, overload) = suffix.split_once('.').ok_or_else(bad)?;
    let op = crate::preflight::math_op(op);
    let unsigned = overload.starts_with("u.");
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
        // IEEE 754 exponent fields, as in the builtin_math capture. Integer
        // comparisons preserve NaNs and subnormals even with fast math enabled.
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
        // Mesa's normalized 4x8 operations take and return float32 vectors.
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
    if op == "convert" {
        let [src] = args else { return Err(bad()) };
        let mut tokens = overload.split('.');
        let scalar = |s| match s {
            Some("u") => Ok(Scalar::Uint),
            Some("s") => Ok(Scalar::Int),
            Some("f") => Ok(Scalar::Float),
            _ => Err(bad()),
        };
        let to = scalar(tokens.next())?;
        let from = scalar(tokens.nth(1))?;
        if src.components() != c
            || (bits == 1 && to != Scalar::Uint)
            || (src.bits() == 1 && from != Scalar::Uint)
            || (to == Scalar::Float) != float
            || (from == Scalar::Float && src.bits() < 16)
        {
            return Err(bad());
        }
        // AIR step uses convert.f.v4f32.u.v4i1. NIR b2f converts true to 1.0.
        let from = if src.bits() == 1 { Scalar::Bool } else { from };
        // nir_builder.c::nir_type_convert implements f2b/i2b as != 0.
        let to = if bits == 1 { Scalar::Bool } else { to };
        return Ok(b.convert(*src, from, to, bits));
    }
    if op == "select" {
        let [no, yes, cond] = args else {
            return Err(bad());
        };
        if cond.bits() != 1 || !matches!(cond.components(),n if n==1 || n==c) {
            return Err(bad());
        }
        return alu(b, "bcsel", &[*cond, *yes, *no]);
    }
    if matches!(op, "length" | "distance" | "dot") {
        if !float
            || c != 1
            || args
                .iter()
                .any(|v| v.bits() != bits || v.components() != args[0].components())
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
            return alu(b, "fabs", &[x]);
        }
        let dot = match x.components() {
            1 => "fmul",
            2 => "fdot2",
            3 => "fdot3",
            4 => "fdot4",
            _ => return Err(bad()),
        };
        let d = alu(b, dot, &[x, y])?;
        return if op == "dot" {
            Ok(d)
        } else {
            alu(b, "fsqrt", &[d])
        };
    }
    // Mesa nir_builder.c broadcasts a scalar edge, bound or mix weight.
    for (i, v) in args.iter().enumerate() {
        let scalar = matches!(
            (op, i),
            ("step", 0) | ("smoothstep", 0 | 1) | ("clamp" | "fclamp", 1 | 2) | ("mix", 2)
        );
        if v.bits() != bits || (v.components() != c && !(scalar && v.components() == 1)) {
            return Err(bad());
        }
    }
    let nir = match (op, args) {
        ("clamp" | "fclamp", [v, lo, hi]) if float || op == "clamp" => {
            let x = alu(b, max, &[*v, *lo])?;
            return alu(b, min, &[x, *hi]);
        }
        ("saturate", _) if float => "fsat",
        ("mix", _) if float => "flrp",
        ("step", [edge, x]) if float => {
            let pred = alu(b, "fge", &[*x, *edge])?;
            return Ok(b.convert(pred, Scalar::Bool, Scalar::Float, bits));
        }
        ("smoothstep", [lo, hi, x]) if float => return Ok(b.smoothstep(*lo, *hi, *x)),
        ("cross", [x, y]) if float && c == 3 => return Ok(b.cross3(*x, *y)),
        ("normalize", [x]) if float => return Ok(b.normalize(*x)),
        ("atan2", [y, x]) if float => return Ok(b.atan2(*y, *x)),
        ("tan", [v]) if float => {
            let s = alu(b, "fsin", &[*v])?;
            let c = alu(b, "fcos", &[*v])?;
            return alu(b, "fdiv", &[s, c]);
        }
        ("sign", _) if float => "fsign",
        ("fract", _) if float => "ffract",
        ("floor", _) if float => "ffloor",
        ("ceil", _) if float => "fceil",
        ("trunc", _) if float => "ftrunc",
        ("exp2", _) if float => "fexp2",
        ("log2", _) if float => "flog2",
        ("pow" | "powr", _) if float => "fpow",
        ("mad", [x, y, z]) if float => {
            let product = alu(b, "fmul", &[*x, *y])?;
            return alu(b, "fadd", &[product, *z]);
        }
        ("fmin3" | "fmax3", [x, y, z]) if float => {
            let op = if op == "fmax3" { max } else { min };
            let pair = alu(b, op, &[*x, *y])?;
            return alu(b, op, &[pair, *z]);
        }
        ("min", _) => min,
        ("max", _) => max,
        ("fmin", _) if float => min,
        ("fmax", _) if float => max,
        ("abs" | "fabs", _) if float => "fabs",
        ("abs", [x]) if unsigned => return Ok(*x),
        ("abs", _) => "iabs",
        // LLVM LangRef permits fusion for llvm.fmuladd (RenderBox vertices).
        ("fma" | "fmuladd", [_, _, _]) if float => "ffma",
        ("sin", _) if float => "fsin",
        ("cos", _) if float => "fcos",
        ("sqrt", _) if float => "fsqrt",
        ("rsqrt", _) if float => "frsq",
        ("popcount", _) if !float => "bit_count",
        ("reverse_bits", _) if !float => "bitfield_reverse",
        ("clz" | "ctz", [x]) if !float && bits == 32 => {
            let n = alu(b, if op == "clz" { "ufind_msb" } else { "find_lsb" }, &[*x])?;
            if op == "clz" {
                let last = b.imm_uint(31);
                return alu(b, "isub", &[last, n]);
            }
            let zero = b.imm_uint(0);
            let empty = alu(b, "ieq", &[*x, zero])?;
            let width = b.imm_uint(32);
            return alu(b, "bcsel", &[empty, width, n]);
        }
        ("dfdx" | "dfdy" | "fwidth", [x])
            if b.stage() == Stage::Fragment && float && matches!(bits, 16 | 32) =>
        {
            if op == "dfdx" {
                return Ok(b.ddx(*x));
            }
            if op == "dfdy" {
                return Ok(b.ddy(*x));
            }
            let dx = b.ddx(*x);
            let dy = b.ddy(*x);
            let x = alu(b, "fabs", &[dx])?;
            let y = alu(b, "fabs", &[dy])?;
            return alu(b, "fadd", &[x, y]);
        }
        _ => return Err(bad()),
    };
    alu(b, nir, args)
}
