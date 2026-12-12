// SPDX-License-Identifier: MIT
//! AIR overloads from the math_trig, math_vectors and vector_ops captures.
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
    let (_, suffix) = name.split_once('.').ok_or_else(bad)?;
    let (op, overload) = suffix.split_once('.').ok_or_else(bad)?;
    let op = op.strip_prefix("fast_").unwrap_or(op);
    let (bits, c) = shape(ty)?;
    let float = ty.is_float_or_float_vec();
    let unsigned = overload.starts_with("u.");
    let (min, max) = if float {
        ("fmin", "fmax")
    } else if unsigned {
        ("umin", "umax")
    } else {
        ("imin", "imax")
    };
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
            || bits == 1
            || src.bits() == 1
            || (to == Scalar::Float) != float
            || (from == Scalar::Float && src.bits() < 16)
        {
            return Err(bad());
        }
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
    if args
        .iter()
        .any(|v| v.bits() != bits || (op != "dot" && v.components() != c))
    {
        return Err(bad());
    }
    let nir = match (op, args) {
        ("clamp", [v, lo, hi]) => {
            let x = alu(b, max, &[*v, *lo])?;
            return alu(b, min, &[x, *hi]);
        }
        ("dot", [x, y]) if float && c == 1 && x.components() == y.components() => {
            match x.components() {
                2 => "fdot2",
                3 => "fdot3",
                4 => "fdot4",
                _ => return Err(bad()),
            }
        }
        ("min", _) => min,
        ("max", _) => max,
        ("fmin", _) if float => min,
        ("fmax", _) if float => max,
        ("abs" | "fabs", _) if float => "fabs",
        ("abs", [x]) if unsigned => return Ok(*x),
        ("abs", _) => "iabs",
        ("fma", _) if float => "ffma",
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
