// SPDX-License-Identifier: MIT
//! Decode the AIR overloads observed in tools/texture_smoke.metal and fs_user.
use crate::{
    lower_air::{alu, bf16_to_f32, f32_to_bf16, shape, Result},
    metadata::{AirArgDesc, AirEntryPoint, ArgSemantic as A},
    nir_ffi::{NirBuilder, NirDef, SamplerDim, Scalar, Stage, TexOpExt, TexSrcKind},
    provenance::integer,
    AirAccess, AirConstant, AirInstrKind as Op, AirKernel, AirType as Ty,
};
#[cfg(test)]
use crate::nir_ffi::TextureOp;

// Turing 20-bit TIC index mask (Mesa nak_nir_lower_tex.c::lower_tex).
const TIC_MASK: u32 = 0x000f_ffff;

// nvd_air_compiler.h reserves pool entry zero. Mesa nak_nir_lower_tex.c
// combines the low 20 TIC bits and high 12 TSC bits of separate sources.
fn pack(semantic: A, slot: u32) -> Result<u32> {
    match semantic {
        A::Texture if slot < 16 => Ok(slot + 1),
        A::Sampler if slot < 16 => Ok((slot + 1) << 20),
        _ => Err(format!("unsupported {semantic:?} binding {slot}")),
    }
}

pub(crate) fn handle(desc: &AirArgDesc) -> Result<u32> {
    if desc.array_size != 1
        || !matches!(
            (&desc.arg.ty, desc.semantic),
            (Ty::Pointer { addr_space: 1, .. }, A::Texture)
                | (Ty::Pointer { addr_space: 2, .. }, A::Sampler)
        )
    {
        return Err("expected a direct texture or sampler argument".into());
    }
    pack(
        desc.semantic,
        desc.binding.ok_or("unbound texture or sampler")?,
    )
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) enum Texture {
    Sample {
        sampler: u32,
        coord: u32,
        op: TextureOp,
        lod: u32,
    },
    Read {
        coord: u32,
        offset: u32,
        lod: u32,
    },
    Write {
        coord: u32,
        value: u32,
    },
    Query {
        lod: u32,
        component: u32,
    },
}

fn is_zero(k: &AirKernel, id: u32) -> bool {
    match k.values.get(id as usize).and_then(|v| v.constant.as_ref()) {
        Some(AirConstant::Data(v)) => v.iter().all(|&x| x == 0),
        Some(c) => c.scalar_bits() == Some(0),
        None => false,
    }
}
fn ty(k: &AirKernel, id: u32) -> Option<&Ty> {
    k.values.get(id as usize).map(|v| &v.ty)
}
fn vector(elem: Ty, len: u32) -> Ty {
    Ty::Vector {
        len,
        elem: Box::new(elem),
    }
}
fn arg(ep: &AirEntryPoint, id: u32, sem: A) -> Option<&AirArgDesc> {
    ep.args
        .iter()
        .find(|a| a.arg.value_id == id && a.semantic == sem)
}
fn read_sampler(k: &AirKernel, id: u32) -> bool {
    k.blocks.iter().flat_map(|b| &b.instrs).any(|i| {
        i.result_id == Some(id)
            && matches!(&i.kind,Op::Call{callee_name,args,..}
            if callee_name=="air.get_read_sampler"&&args.is_empty())
    })
}
// A bound sampler selects pixel or normalized coordinates (Mesa
// nvk_sampler.c, FLOAT_COORD_NORMALIZATION). The AIR flag is for offset
// handling. Pass coordinates through unchanged. Outside fragment shaders
// AIR implicit/bias sampling uses level zero plus the supplied bias.
#[cfg(test)]
fn sample_op(stage: Stage, level: bool, zero_lod: bool) -> TextureOp {
    if level || stage != Stage::Fragment {
        TextureOp::Level
    } else if zero_lod {
        TextureOp::Sample
    } else {
        TextureOp::Bias
    }
}
fn access_mode(access: AirAccess, sampled: bool, write: bool, mode: Option<i64>) -> bool {
    matches!(
        (access, sampled, write, mode),
        (AirAccess::Read, true, false, Some(0))
            | (AirAccess::Read, false, false, Some(1))
            | (AirAccess::Write, false, true, Some(2))
            | (AirAccess::ReadWrite, false, false, Some(1 | 3))
            | (AirAccess::ReadWrite, false, true, Some(2 | 3))
    )
}

#[cfg(test)]
pub(crate) fn decode(
    k: &AirKernel,
    ep: &AirEntryPoint,
    stage: Stage,
    name: &str,
    args: &[u32],
) -> Result<(u32, Texture)> {
    let bad = || format!("unsupported texture binding or operands @{name}");
    let &t = args.first().ok_or_else(bad)?;
    let desc = arg(ep, t, A::Texture).ok_or_else(bad)?;
    let int = |n| ty(k, n) == Some(&Ty::Int(32));
    let mode_ok = |m, w| int(m) && access_mode(desc.arg.access, desc.sampled, w, integer(k, m));
    let ivec2 = |n| ty(k, n) == Some(&vector(Ty::Int(32), 2));
    let op = match (name, args) {
        ("air.get_width_texture_2d" | "air.get_height_texture_2d", &[_, lod]) if int(lod) => {
            Texture::Query {
                lod,
                component: u32::from(name == "air.get_height_texture_2d"),
            }
        }
        ("air.write_texture_2d.v4f32", &[_, coord, value, mip, mode])
            if ivec2(coord)
                && ty(k, value) == Some(&vector(Ty::Float, 4))
                && int(mip)
                && is_zero(k, mip)
                && mode_ok(mode, true) =>
        {
            Texture::Write { coord, value }
        }
        ("air.read_texture_2d.v4f32", &[_, s, coord, offset, lod, mode])
            if read_sampler(k, s)
                && ivec2(coord)
                && ivec2(offset)
                && int(lod)
                && mode_ok(mode, false) =>
        {
            Texture::Read { coord, offset, lod }
        }
        (
            "air.sample_texture_2d.v4f32",
            &[_, sampler, coord, flag, off, level, lod, min_lod, mode],
        ) if desc.sampled
            && arg(ep, sampler, A::Sampler).is_some()
            && ty(k, coord) == Some(&vector(Ty::Float, 2))
            && ty(k, flag) == Some(&Ty::Int(1))
            && matches!(integer(k, flag), Some(-1 | 1))
            && ivec2(off)
            && is_zero(k, off)
            && ty(k, level) == Some(&Ty::Int(1))
            && ty(k, lod) == Some(&Ty::Float)
            && ty(k, min_lod) == Some(&Ty::Float)
            && is_zero(k, min_lod)
            && mode_ok(mode, false) =>
        {
            let explicit = match integer(k, level) {
                Some(1 | -1) => true,
                Some(0) => false,
                _ => return Err(bad()),
            };
            Texture::Sample {
                sampler,
                coord,
                op: sample_op(stage, explicit, is_zero(k, lod)),
                lod,
            }
        }
        _ => return Err(bad()),
    };
    Ok((t, op))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TexCallOp {
    Sample,
    SampleCompare,
    Gather,
    GatherCompare,
    Read,
    Write,
    QueryLod,
    QueryDim,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TexCallInfo {
    pub op: TexCallOp,
    pub dim: SamplerDim,
    pub is_array: bool,
    pub is_ms: bool,
    pub is_depth: bool,
    pub is_grad: bool,
}

fn has_token(s: &str, tok: &str) -> bool {
    s.split(['_', '.']).any(|t| t == tok)
}

pub(crate) fn parse_call(name: &str) -> Option<TexCallInfo> {
    if !name.starts_with("air.") {
        return None;
    }
    let op = if name.starts_with("air.sample_compare_") {
        TexCallOp::SampleCompare
    } else if name.starts_with("air.sample_texture_") || name.starts_with("air.sample_depth_") {
        TexCallOp::Sample
    } else if name.starts_with("air.gather_compare_") {
        TexCallOp::GatherCompare
    } else if name.starts_with("air.gather_texture_")
        || name.starts_with("air.gather_depth_")
        || name.starts_with("air.gather_")
    {
        TexCallOp::Gather
    } else if name.starts_with("air.read_texture_") || name.starts_with("air.read_depth_") {
        TexCallOp::Read
    } else if name.starts_with("air.write_texture_") {
        TexCallOp::Write
    } else if name.starts_with("air.calculate_clamped_lod_")
        || name.starts_with("air.calculate_unclamped_lod_")
        || name.starts_with("air.compute_lod_")
    {
        TexCallOp::QueryLod
    } else if name.starts_with("air.get_width")
        || name.starts_with("air.get_height")
        || name.starts_with("air.get_depth")
        || name.starts_with("air.get_array_size")
        || name.starts_with("air.get_num_mip_levels")
        || name.starts_with("air.get_num_samples")
    {
        TexCallOp::QueryDim
    } else {
        return None;
    };

    let is_depth = has_token(name, "depth") && op != TexCallOp::QueryDim;
    let is_grad = has_token(name, "grad");
    let is_array = has_token(name, "array");
    let is_ms = has_token(name, "ms");
    let dim = if has_token(name, "buffer") {
        SamplerDim::Buf
    } else if is_ms {
        SamplerDim::Ms
    } else if has_token(name, "cube") {
        SamplerDim::Cube
    } else if has_token(name, "3d") {
        SamplerDim::D3
    } else if has_token(name, "1d") {
        SamplerDim::D1
    } else {
        SamplerDim::D2
    };
    Some(TexCallInfo {
        op,
        dim,
        is_array,
        is_ms,
        is_depth,
        is_grad,
    })
}

fn is_int_offset(k: &AirKernel, id: u32, base_comps: u32) -> bool {
    match ty(k, id) {
        Some(Ty::Int(w)) if base_comps == 1 && *w > 1 => true,
        Some(Ty::Vector { elem, .. }) => matches!(elem.as_ref(), Ty::Int(w) if *w > 1),
        _ => false,
    }
}

fn is_i1(k: &AirKernel, id: u32) -> bool {
    ty(k, id) == Some(&Ty::Int(1))
}

fn is_fp(k: &AirKernel, id: u32) -> bool {
    ty(k, id).is_some_and(Ty::is_float_or_float_vec)
}

fn is_ptr(k: &AirKernel, id: u32) -> bool {
    matches!(ty(k, id), Some(Ty::Pointer { .. }))
}

fn to_u32<'id>(b: &mut NirBuilder<'id>, v: NirDef<'id>) -> NirDef<'id> {
    let v = if v.components() != 1 {
        b.channel(v, 0)
    } else {
        v
    };
    if v.bits() == 32 {
        v
    } else {
        b.convert(v, Scalar::Uint, Scalar::Uint, 32)
    }
}

fn to_i32_vec<'id>(b: &mut NirBuilder<'id>, v: NirDef<'id>, comps: u32, signed: bool) -> NirDef<'id> {
    let v = if v.bits() == 32 {
        v
    } else {
        let sc = if signed { Scalar::Int } else { Scalar::Uint };
        b.convert(v, sc, sc, 32)
    };
    if v.components() == comps {
        v
    } else {
        b.resize(v, comps, 0)
    }
}

fn to_f32<'id>(b: &mut NirBuilder<'id>, k: &AirKernel, id: u32, v: NirDef<'id>) -> Result<NirDef<'id>> {
    if ty(k, id).is_some_and(Ty::is_bfloat_or_bfloat_vec) && v.bits() == 16 {
        bf16_to_f32(b, v)
    } else if v.bits() != 32 {
        Ok(b.convert(v, Scalar::Float, Scalar::Float, 32))
    } else {
        Ok(v)
    }
}

/// Lower MSL 2.x-3.2 direct and bindless texture/image calls to Mesa NIR `tex`
/// and `bindless_image_store` instructions (adapted from ref-lzhoang-nvdriver
/// air_lower_texture.cpp and Mesa nak_nir_lower_tex.c).
#[allow(clippy::too_many_arguments)]
pub(crate) fn lower_call<'id>(
    b: &mut NirBuilder<'id>,
    k: &AirKernel,
    ep: &AirEntryPoint,
    name: &str,
    tc: TexCallInfo,
    args: &[u32],
    vals: &[NirDef<'id>],
    result_ty: &Ty,
    sampled_tex0: &mut bool,
) -> Result<Option<Vec<NirDef<'id>>>> {
    let bad = || format!("unsupported texture call or operands @{name}");
    if args.is_empty() || vals.len() != args.len() {
        return Err(bad());
    }
    let tex_id = args[0];
    let direct_desc = arg(ep, tex_id, A::Texture);

    // Mask low 20 bits for Turing bindless TIC handle (direct handles are slot+1).
    let raw_tex_h = to_u32(b, vals[0]);
    let tic_mask = b.imm_uint(TIC_MASK);
    let tex_h = alu(b, "iand", &[raw_tex_h, tic_mask])?;

    let base_comps: u32 = match tc.dim {
        SamplerDim::D1 | SamplerDim::Buf => 1,
        SamplerDim::D3 | SamplerDim::Cube => 3,
        SamplerDim::D2 | SamplerDim::Ms => 2,
    };
    let total_coord_comps = base_comps + u32::from(tc.is_array);

    if tc.op == TexCallOp::Write {
        if args.len() < 3 {
            return Err(bad());
        }
        if let Some(desc) = direct_desc {
            if let Some(&mode_id) = args.last() {
                if !access_mode(desc.arg.access, desc.sampled, true, integer(k, mode_id)) {
                    return Err(bad());
                }
            }
        }
        let raw_coord = to_i32_vec(b, vals[1], base_comps, false);
        let (coord, val_idx, lod_idx) = if tc.is_array {
            if args.len() < 4 {
                return Err(bad());
            }
            let slice = to_u32(b, vals[2]);
            let zero = b.imm_uint(0);
            let mut lanes = [zero; 4];
            for (i, slot) in lanes.iter_mut().enumerate().take(base_comps as usize) {
                *slot = b.channel(raw_coord, i as u32);
            }
            lanes[base_comps as usize] = slice;
            (b.vector(&lanes), 3usize, 4usize)
        } else {
            (b.resize(raw_coord, 4, 0), 2usize, 3usize)
        };
        let val_ty = ty(k, args[val_idx]).ok_or_else(bad)?;
        let val_fp = val_ty.is_float_or_float_vec()
            || name.contains(".f.")
            || name.contains("f16")
            || name.contains("f32")
            || name.contains("bf16");
        let val_signed = !val_fp
            && (name.contains(".s.")
                || name.contains("i32")
                || name.contains("i16")
                || name.contains("i8"));
        let mut val = vals[val_idx];
        if val_ty.is_bfloat_or_bfloat_vec() && val.bits() == 16 {
            val = bf16_to_f32(b, val)?;
        } else if val.bits() != 32 {
            let sc = if val_fp {
                Scalar::Float
            } else if val_signed {
                Scalar::Int
            } else {
                Scalar::Uint
            };
            val = b.convert(val, sc, sc, 32);
        }
        let val4 = if val.components() == 4 {
            val
        } else {
            b.resize(val, 4, 0)
        };
        let lod = if tc.dim != SamplerDim::Buf && lod_idx + 1 < args.len() {
            Some(to_u32(b, vals[lod_idx]))
        } else {
            None
        };
        let src_scalar = if val_fp {
            Scalar::Float
        } else if val_signed {
            Scalar::Int
        } else {
            Scalar::Uint
        };
        b.image_store(tc.dim, tc.is_array, src_scalar, tex_h, coord, val4, lod);
        return Ok(None);
    }

    if tc.op == TexCallOp::QueryDim {
        let is_levels = name.contains("num_mip_levels");
        let is_samples = name.contains("num_samples");
        let (texop, srcs): (TexOpExt, Vec<(TexSrcKind, NirDef<'id>)>) = if is_levels {
            (TexOpExt::QueryLevels, vec![(TexSrcKind::TextureHandle, tex_h)])
        } else if is_samples {
            (TexOpExt::TextureSamples, vec![(TexSrcKind::TextureHandle, tex_h)])
        } else {
            let lod = if args.len() >= 2 {
                to_u32(b, vals[1])
            } else {
                b.imm_uint(0)
            };
            (
                TexOpExt::Txs,
                vec![
                    (TexSrcKind::TextureHandle, tex_h),
                    (TexSrcKind::Lod, lod),
                ],
            )
        };
        let raw = b.tex_ext(texop, tc.dim, tc.is_array, false, Scalar::Uint, &srcs, 0, 0);
        let out_c = raw.components();
        let ch = if name.contains("height") {
            1
        } else if name.contains("depth") || name.contains("array_size") {
            if tc.dim == SamplerDim::D1 && tc.is_array {
                1
            } else {
                2
            }
        } else {
            0
        }
        .min(out_c - 1);
        let scalar = if out_c == 1 { raw } else { b.channel(raw, ch) };
        let (dst_bits, _) = shape(result_ty)?;
        let res = if dst_bits == 32 {
            scalar
        } else {
            b.convert(scalar, Scalar::Uint, Scalar::Uint, dst_bits)
        };
        return Ok(Some(vec![res]));
    }

    if tc.op == TexCallOp::QueryLod {
        if args.len() < 3 {
            return Err(bad());
        }
        let (dst_bits, dst_c) = shape(result_ty)?;
        if b.stage() != Stage::Fragment {
            return Ok(Some(vec![b.zero(dst_c, dst_bits)]));
        }
        let samp_h = to_u32(b, vals[1]);
        let coord = to_f32(b, k, args[2], vals[2])?;
        let coord = if coord.components() == base_comps {
            coord
        } else {
            b.resize(coord, base_comps, 0)
        };
        let srcs = [
            (TexSrcKind::TextureHandle, tex_h),
            (TexSrcKind::SamplerHandle, samp_h),
            (TexSrcKind::Coord, coord),
        ];
        let lod2 = b.tex_ext(
            TexOpExt::Lod,
            tc.dim,
            tc.is_array,
            false,
            Scalar::Float,
            &srcs,
            base_comps,
            0,
        );
        let mut out = if dst_c >= 2 {
            if lod2.components() == dst_c {
                lod2
            } else {
                b.resize(lod2, dst_c, 0)
            }
        } else if name.contains("unclamped") {
            b.channel(lod2, 1)
        } else {
            b.channel(lod2, 0)
        };
        if result_ty.is_bfloat_or_bfloat_vec() {
            out = f32_to_bf16(b, out)?;
        } else if dst_bits != 32 {
            out = b.convert(out, Scalar::Float, Scalar::Float, dst_bits);
        }
        return Ok(Some(vec![out]));
    }

    // Sample / SampleCompare / Gather / GatherCompare / Read
    let (returns_sparse_struct, texel_ty) = match result_ty {
        Ty::Struct { fields, .. } if !fields.is_empty() => (true, &fields[0]),
        other => (false, other),
    };
    let (dst_bits, dst_c) = shape(texel_ty)?;
    let dst_fp = texel_ty.is_float_or_float_vec();

    let is_sample_cmp = tc.op == TexCallOp::SampleCompare;
    let is_gather_cmp = tc.op == TexCallOp::GatherCompare;
    let is_sample = matches!(tc.op, TexCallOp::Sample | TexCallOp::SampleCompare);
    let is_gather = matches!(tc.op, TexCallOp::Gather | TexCallOp::GatherCompare);
    let is_read = tc.op == TexCallOp::Read;
    let is_shadow = is_sample_cmp || is_gather_cmp;

    if let Some(desc) = direct_desc {
        if let Some(&mode_id) = args.last() {
            if !access_mode(desc.arg.access, desc.sampled, false, integer(k, mode_id)) {
                return Err(bad());
            }
        }
        if desc.binding == Some(0) {
            *sampled_tex0 = true;
        }
    }

    let mut samp_h: Option<NirDef<'id>> = None;
    let mut coord: Option<NirDef<'id>> = None;
    let mut slice: Option<NirDef<'id>> = None;
    let mut lod: Option<NirDef<'id>> = None;
    let mut bias: Option<NirDef<'id>> = None;
    let mut min_lod: Option<NirDef<'id>> = None;
    let mut ddx: Option<NirDef<'id>> = None;
    let mut ddy: Option<NirDef<'id>> = None;
    let mut comparator: Option<NirDef<'id>> = None;
    let mut ms_idx: Option<NirDef<'id>> = None;
    let mut offset: Option<NirDef<'id>> = None;
    let mut explicit_lod = false;
    let mut gather_comp = 0u32;

    if is_sample || is_gather {
        if args.len() < 3 {
            return Err(bad());
        }
        samp_h = Some(to_u32(b, vals[1]));
        let mut next = 2usize;
        // Depth / sample_compare AIR calls prepend an i32 compare/mode flag before coord.
        if (is_shadow || tc.is_depth)
            && next < args.len()
            && matches!(ty(k, args[next]), Some(Ty::Int(_)))
        {
            next += 1;
        }
        if next < args.len() {
            coord = Some(to_f32(b, k, args[next], vals[next])?);
            next += 1;
        }
        if tc.is_array && next < args.len() {
            let s_u32 = to_u32(b, vals[next]);
            slice = Some(b.convert(s_u32, Scalar::Uint, Scalar::Float, 32));
            next += 1;
        }
        if is_shadow && next < args.len() {
            let c = to_f32(b, k, args[next], vals[next])?;
            comparator = Some(if c.components() == 1 { c } else { b.channel(c, 0) });
            next += 1;
        }
        let parse_opt_offset = |next: &mut usize, offset: &mut Option<NirDef<'id>>, b: &mut NirBuilder<'id>| {
            if *next < args.len() && is_i1(k, args[*next]) {
                *next += 1;
            }
            if *next < args.len() && is_int_offset(k, args[*next], base_comps) {
                if !is_zero(k, args[*next]) {
                    *offset = Some(to_i32_vec(b, vals[*next], base_comps, true));
                }
                *next += 1;
            }
        };
        if tc.is_grad {
            if next + 1 < args.len() {
                let gx = to_f32(b, k, args[next], vals[next])?;
                let gy = to_f32(b, k, args[next + 1], vals[next + 1])?;
                ddx = Some(if gx.components() == base_comps {
                    gx
                } else {
                    b.resize(gx, base_comps, 0)
                });
                ddy = Some(if gy.components() == base_comps {
                    gy
                } else {
                    b.resize(gy, base_comps, 0)
                });
                next += 2;
            }
            if next < args.len() && is_fp(k, args[next]) {
                if !is_zero(k, args[next]) {
                    let ml = to_f32(b, k, args[next], vals[next])?;
                    min_lod = Some(if ml.components() == 1 { ml } else { b.channel(ml, 0) });
                }
                next += 1;
            }
            parse_opt_offset(&mut next, &mut offset, b);
        } else if is_gather {
            parse_opt_offset(&mut next, &mut offset, b);
            if !is_gather_cmp {
                while next < args.len() {
                    if is_i1(k, args[next]) {
                        next += 1;
                        continue;
                    }
                    if let Some(c) = integer(k, args[next]) {
                        gather_comp = (c as u32) & 3;
                    }
                    break;
                }
            }
        } else {
            parse_opt_offset(&mut next, &mut offset, b);
            if next + 1 < args.len() && is_i1(k, args[next]) {
                let is_lvl = matches!(integer(k, args[next]), Some(v) if v != 0);
                let lb_id = args[next + 1];
                if is_fp(k, lb_id) {
                    let lb = to_f32(b, k, lb_id, vals[next + 1])?;
                    let lb = if lb.components() == 1 { lb } else { b.channel(lb, 0) };
                    if is_lvl {
                        lod = Some(lb);
                        explicit_lod = true;
                    } else if !is_zero(k, lb_id) {
                        bias = Some(lb);
                    }
                }
                next += 2;
                if next < args.len() && is_fp(k, args[next]) && !is_zero(k, args[next]) {
                    let ml = to_f32(b, k, args[next], vals[next])?;
                    min_lod = Some(if ml.components() == 1 { ml } else { b.channel(ml, 0) });
                }
            }
        }
    } else if is_read {
        let mut next = 1usize;
        if next < args.len() && (read_sampler(k, args[next]) || is_ptr(k, args[next])) {
            next += 1;
        }
        if next < args.len() {
            let mut c = to_i32_vec(b, vals[next], base_comps, false);
            next += 1;
            if tc.is_array && next < args.len() {
                slice = Some(to_u32(b, vals[next]));
                next += 1;
            }
            if tc.is_ms && next < args.len() {
                ms_idx = Some(to_u32(b, vals[next]));
            } else if tc.dim != SamplerDim::Buf {
                if next + 1 < args.len() && is_int_offset(k, args[next], base_comps) {
                    if !is_zero(k, args[next]) {
                        let off_v = to_i32_vec(b, vals[next], base_comps, true);
                        c = alu(b, "iadd", &[c, off_v])?;
                    }
                    next += 1;
                }
                if next + 1 < args.len() {
                    lod = Some(to_u32(b, vals[next]));
                }
            }
            coord = Some(c);
        }
    }

    let base_coord = match coord {
        Some(c) if c.components() == base_comps => c,
        Some(c) => b.resize(c, base_comps, 0),
        None => b.zero(base_comps, 32),
    };
    let final_coord = if tc.is_array {
        let mut lanes = Vec::with_capacity(total_coord_comps as usize);
        for i in 0..base_comps {
            lanes.push(b.channel(base_coord, i));
        }
        lanes.push(slice.unwrap_or_else(|| {
            if is_read {
                b.imm_uint(0)
            } else {
                b.imm_float(0.0)
            }
        }));
        b.vector(&lanes)
    } else {
        base_coord
    };

    // NAK TXD supports <= 2D non-shadow non-cube gradients without min_lod.
    let use_hw_txd = tc.is_grad
        && ddx.is_some()
        && ddy.is_some()
        && !is_shadow
        && min_lod.is_none()
        && base_comps <= 2
        && tc.dim != SamplerDim::Cube;
    if tc.is_grad && !use_hw_txd {
        if let (Some(gx), Some(gy)) = (ddx, ddy) {
            let zero = b.imm_uint(0);
            let txs = b.tex_ext(
                TexOpExt::Txs,
                tc.dim,
                tc.is_array,
                false,
                Scalar::Uint,
                &[(TexSrcKind::TextureHandle, tex_h), (TexSrcKind::Lod, zero)],
                0,
                0,
            );
            let one_u = b.imm_uint(1);
            let mut dim_lanes = Vec::with_capacity(base_comps as usize);
            for i in 0..base_comps {
                let d = if txs.components() == 1 {
                    txs
                } else {
                    b.channel(txs, i.min(txs.components() - 1))
                };
                let clamped = alu(b, "umax", &[d, one_u])?;
                dim_lanes.push(b.convert(clamped, Scalar::Uint, Scalar::Float, 32));
            }
            let dims_f = if base_comps == 1 {
                dim_lanes[0]
            } else {
                b.vector(&dim_lanes)
            };
            let sx = alu(b, "fmul", &[gx, dims_f])?;
            let sy = alu(b, "fmul", &[gy, dims_f])?;
            let dot_op = match base_comps {
                1 => "fmul",
                2 => "fdot2",
                3 => "fdot3",
                _ => "fdot4",
            };
            let dx2 = alu(b, dot_op, &[sx, sx])?;
            let dy2 = alu(b, dot_op, &[sy, sy])?;
            let rho2 = alu(b, "fmax", &[dx2, dy2])?;
            let eps = b.imm_float(1e-12);
            let clamped = alu(b, "fmax", &[rho2, eps])?;
            let l2 = alu(b, "flog2", &[clamped])?;
            let half = b.imm_float(0.5);
            lod = Some(alu(b, "fmul", &[l2, half])?);
            explicit_lod = true;
        }
    }

    let tex_op = if is_read {
        if tc.is_ms {
            TexOpExt::TxfMs
        } else {
            TexOpExt::Txf
        }
    } else if is_gather {
        TexOpExt::Tg4
    } else if use_hw_txd {
        TexOpExt::Txd
    } else if explicit_lod || b.stage() != Stage::Fragment {
        let mut l = lod.or(bias).unwrap_or_else(|| b.imm_float(0.0));
        if let Some(ml) = min_lod.take() {
            l = alu(b, "fmax", &[l, ml])?;
        }
        lod = Some(l);
        TexOpExt::Txl
    } else if bias.is_some() {
        TexOpExt::Txb
    } else {
        TexOpExt::Tex
    };

    let mut srcs: Vec<(TexSrcKind, NirDef<'id>)> = Vec::with_capacity(8);
    srcs.push((TexSrcKind::TextureHandle, tex_h));
    if let Some(sh) = samp_h {
        srcs.push((TexSrcKind::SamplerHandle, sh));
    }
    srcs.push((TexSrcKind::Coord, final_coord));
    if let Some(off) = offset {
        srcs.push((TexSrcKind::Offset, off));
    }
    let real_shadow = is_shadow && comparator.is_some();
    if let Some(cmp) = comparator {
        srcs.push((TexSrcKind::Comparator, cmp));
    }
    match tex_op {
        TexOpExt::TxfMs => {
            let idx = ms_idx.unwrap_or_else(|| b.imm_uint(0));
            srcs.push((TexSrcKind::MsIndex, idx));
        }
        TexOpExt::Txf if tc.dim != SamplerDim::Buf => {
            let l = lod.unwrap_or_else(|| b.imm_uint(0));
            srcs.push((TexSrcKind::Lod, l));
        }
        TexOpExt::Txl => {
            let l = lod.unwrap_or_else(|| b.imm_float(0.0));
            srcs.push((TexSrcKind::Lod, l));
        }
        TexOpExt::Txb => {
            if let Some(bi) = bias {
                srcs.push((TexSrcKind::Bias, bi));
            }
            if let Some(ml) = min_lod {
                srcs.push((TexSrcKind::MinLod, ml));
            }
        }
        TexOpExt::Tex => {
            if let Some(ml) = min_lod {
                srcs.push((TexSrcKind::MinLod, ml));
            }
        }
        TexOpExt::Txd => {
            if let (Some(gx), Some(gy)) = (ddx, ddy) {
                srcs.push((TexSrcKind::Ddx, gx));
                srcs.push((TexSrcKind::Ddy, gy));
            }
        }
        _ => {}
    }

    let dest_scalar = if dst_fp { Scalar::Float } else { Scalar::Uint };
    let tex_res = b.tex_ext(
        tex_op,
        tc.dim,
        tc.is_array,
        real_shadow,
        dest_scalar,
        &srcs,
        total_coord_comps,
        if tex_op == TexOpExt::Tg4 && !real_shadow {
            gather_comp
        } else {
            0
        },
    );

    let mut texel = if tex_res.components() == dst_c {
        tex_res
    } else {
        b.resize(tex_res, dst_c, 0)
    };
    if texel_ty.is_bfloat_or_bfloat_vec() {
        texel = f32_to_bf16(b, texel)?;
    } else if dst_bits != 32 {
        texel = b.convert(texel, dest_scalar, dest_scalar, dst_bits);
    }

    if returns_sparse_struct {
        let status = b.undef(1, 8);
        Ok(Some(vec![texel, status]))
    } else {
        Ok(Some(vec![texel]))
    }
}

// Interface measured in MPSImage's F7H. With the unspecialized boolean
// constant false, the helper returns the color of one level-zero sample.
// Check the selected path before replacing anything, including its result
// PHI. Other helper definitions and specializations must fail closed.
const SAMPLE_WRAPPER: &str = "_ZN23_MPSGaussianBlurTexture6sampleEN5metal7samplerEDv2_f";
fn default_sample_path(bytes: &[u8], fc: u32) -> Option<()> {
    let (base, blocks, values) = crate::parser::helper_body(bytes, SAMPLE_WRAPPER).ok()?;
    let constant = |n: u32| values.get(n as usize)?.constant.as_ref();
    let zero = |n| matches!(constant(n), Some(AirConstant::Null | AirConstant::Int(0)));
    let [load, cmp, br] = blocks.first()?.instrs.as_slice() else {
        return None;
    };
    let Op::Load {
        ptr,
        volatile: false,
        ..
    } = load.kind
    else {
        return None;
    };
    if values.get(ptr as usize)?.name.as_deref() != Some("_ZL24kUseSoftwareLinearFilter") {
        return None;
    }
    let (_, init, _) =
        crate::parser::helper_body(bytes, "_GLOBAL__sub_I_MPSGaussianBlur.metal").ok()?;
    let [ctor] = init.as_slice() else { return None };
    let [get, set, done] = ctor.instrs.as_slice() else {
        return None;
    };
    if !matches!(get.kind,Op::Load{ptr,volatile:false,..} if ptr==fc)
        || !matches!(set.kind,Op::Store{ptr:p,val,volatile:false,..} if p==ptr && Some(val)==get.result_id)
        || !matches!(done.kind, Op::Ret { val: None })
    {
        return None;
    }
    let Op::ICmp { pred: 32, lhs, rhs } = cmp.kind else {
        return None;
    };
    let Op::Br {
        cond: Some(cond),
        true_bb,
        ..
    } = br.kind
    else {
        return None;
    };
    if load.result_id != Some(lhs) || !zero(rhs) || cmp.result_id != Some(cond) {
        return None;
    }
    let [gep, tex, call, color, exit] = blocks.get(true_bb as usize)?.instrs.as_slice() else {
        return None;
    };
    let Op::Gep {
        ptr, ref indices, ..
    } = gep.kind
    else {
        return None;
    };
    if ptr != base
        || indices.len() != 3
        || !indices.iter().copied().all(zero)
        || !matches!(tex.kind,Op::Load{ptr,volatile:false,..} if Some(ptr)==gep.result_id)
    {
        return None;
    }
    let Op::Call {
        callee_name, args, ..
    } = &call.kind
    else {
        return None;
    };
    let &[t, s, c, flag, off, level, lod, min, mode] = args.as_slice() else {
        return None;
    };
    if callee_name != "air.sample_texture_2d.v4f32"
        || Some(t) != tex.result_id
        || s != base + 1
        || c != base + 2
        || !matches!(constant(flag), Some(AirConstant::Int(-1 | 1)))
        || ![off, level, lod, min, mode].into_iter().all(zero)
        || !matches!(&color.kind,Op::ExtractValue{aggregate,indices} if Some(*aggregate)==call.result_id && indices==&[0])
    {
        return None;
    }
    let Op::Br {
        cond: None,
        true_bb: join,
        ..
    } = exit.kind
    else {
        return None;
    };
    let [phi, ret] = blocks.get(join as usize)?.instrs.as_slice() else {
        return None;
    };
    let color = color.result_id?;
    if !matches!(&phi.kind,Op::Phi{incoming} if incoming.contains(&(color,true_bb)))
        || !matches!(ret.kind,Op::Ret{val:Some(v)} if Some(v)==phi.result_id)
    {
        return None;
    }
    Some(())
}

pub(crate) fn fold_sample_wrapper(
    bytes: &[u8],
    k: &mut AirKernel,
    ep: &AirEntryPoint,
    constants: &[crate::metadata::FunctionConstant],
) -> Result<()> {
    use crate::{ir::AirValue, provenance::operands, AirInstr};
    let bad = || "unsupported texture sample wrapper".to_string();
    let Some(obj) = k
        .blocks
        .iter()
        .flat_map(|b| &b.instrs)
        .find_map(|i| match &i.kind {
            Op::Call {
                callee_name, args, ..
            } if callee_name == SAMPLE_WRAPPER => args.first().copied(),
            _ => None,
        })
    else {
        return Ok(());
    };
    let fc = constants
        .iter()
        .find(|c| {
            c.name.as_deref() == Some("kUseSoftwareLinearFilter")
                && c.type_name.as_deref() == Some("bool")
                && c.index == 0
        })
        .ok_or_else(bad)?;
    if k.stage != 0 || default_sample_path(bytes, fc.global_value_id).is_none() {
        return Err(bad());
    }
    // Promote only a private, non-escaping wrapper initialized once before
    // every use. Neither the lifetime cast nor the field pointer may escape.
    let mut allocated = false;
    let mut field = None;
    let mut alias = None;
    let mut source = None;
    for (bb, block) in k.blocks.iter().enumerate() {
        for i in &block.instrs {
            match &i.kind {
                Op::Alloca { count, .. }
                    if i.result_id == Some(obj)
                        && bb == 0
                        && integer(k, *count) == Some(1)
                        && matches!(&i.result_ty,Ty::Pointer{addr_space:0,pointee} if crate::provenance::layout(pointee)==Some((8,8))) =>
                {
                    allocated = true
                }
                Op::Cast { opcode: 11, src }
                    if *src == obj && allocated && bb == 0 && alias.is_none() =>
                {
                    alias = i.result_id
                }
                Op::Gep { ptr, indices, .. }
                    if *ptr == obj
                        && allocated
                        && bb == 0
                        && field.is_none()
                        && indices.len() == 3
                        && indices.iter().all(|&v| integer(k, v) == Some(0)) =>
                {
                    field = i.result_id
                }
                Op::Store {
                    ptr,
                    val,
                    volatile: false,
                    ..
                } if Some(*ptr) == field
                    && bb == 0
                    && source.is_none()
                    && arg(ep, *val, A::Texture).is_some_and(|a| a.sampled) =>
                {
                    source = Some(*val)
                }
                Op::Call {
                    callee_name, args, ..
                } if callee_name == SAMPLE_WRAPPER => {
                    let &[this, s, c] = args.as_slice() else {
                        return Err(bad());
                    };
                    if this != obj
                        || source.is_none()
                        || arg(ep, s, A::Sampler).is_none()
                        || ty(k, c) != Some(&vector(Ty::Float, 2))
                        || i.result_ty != vector(Ty::Float, 4)
                    {
                        return Err(bad());
                    }
                }
                Op::Call {
                    callee_name, args, ..
                } if callee_name.starts_with("llvm.lifetime.")
                    && args.len() == 2
                    && Some(args[1]) == alias => {}
                op if operands(op)
                    .iter()
                    .any(|&n| n == obj || Some(n) == field || Some(n) == alias) =>
                {
                    return Err(bad())
                }
                _ => (),
            }
        }
    }
    let t = source.ok_or_else(bad)?;
    let mut constant = |ty, c| {
        let mut v = AirValue::ssa(ty);
        v.constant = Some(c);
        let id = k.values.len() as u32;
        k.values.push(v);
        id
    };
    let yes = constant(Ty::Int(1), AirConstant::Int(-1));
    let off = constant(vector(Ty::Int(32), 2), AirConstant::Null);
    let lod = constant(Ty::Float, AirConstant::Null);
    let mode = constant(Ty::Int(32), AirConstant::Null);
    let result = Ty::Struct {
        name: None,
        packed: false,
        fields: vec![vector(Ty::Float, 4), Ty::Int(8)],
    };
    for block in &mut k.blocks {
        for mut i in std::mem::take(&mut block.instrs) {
            if i.result_id
                .is_some_and(|n| n == obj || Some(n) == field || Some(n) == alias)
                || matches!(i.kind,Op::Store{ptr,..} if Some(ptr)==field)
            {
                continue;
            }
            if let Op::Call {
                callee_name, args, ..
            } = &i.kind
            {
                if callee_name.starts_with("llvm.lifetime.")
                    && args.len() == 2
                    && Some(args[1]) == alias
                {
                    continue;
                }
                if callee_name == SAMPLE_WRAPPER {
                    let id = k.values.len() as u32;
                    k.values.push(AirValue::ssa(result.clone()));
                    block.instrs.push(AirInstr {
                        result_id: Some(id),
                        result_ty: result.clone(),
                        kind: Op::Call {
                            callee_name: "air.sample_texture_2d.v4f32".into(),
                            args: vec![t, args[1], args[2], yes, off, yes, lod, lod, mode],
                            flags: 0,
                        },
                    });
                    i.kind = Op::ExtractValue {
                        aggregate: id,
                        indices: vec![0],
                    };
                }
            }
            block.instrs.push(i)
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_pool_indices() {
        for t in 0..16 {
            for s in 0..16 {
                let h = pack(A::Texture, t).unwrap() | pack(A::Sampler, s).unwrap();
                assert_eq!(h & 0xfffff, t + 1);
                assert_eq!(h >> 20, s + 1);
            }
        }
        for sem in [A::Texture, A::Sampler] {
            assert!(pack(sem, 16).is_err());
            assert!(pack(sem, u32::MAX).is_err());
        }
        assert!(pack(A::Buffer, 0).is_err());
    }

    #[test]
    fn stage_lod_policy() {
        for stage in [Stage::Compute, Stage::Vertex] {
            assert_eq!(sample_op(stage, false, true), TextureOp::Level);
            assert_eq!(sample_op(stage, false, false), TextureOp::Level);
        }
        assert_eq!(sample_op(Stage::Fragment, false, true), TextureOp::Sample);
        assert_eq!(sample_op(Stage::Fragment, false, false), TextureOp::Bias);
        assert_eq!(sample_op(Stage::Fragment, true, true), TextureOp::Level);
    }

    #[test]
    fn access_must_match_reflection() {
        use AirAccess::*;
        assert!(access_mode(Read, true, false, Some(0)));
        assert!(access_mode(Read, false, false, Some(1)));
        assert!(access_mode(Write, false, true, Some(2)));
        assert!(!access_mode(Read, false, true, Some(2)));
        assert!(!access_mode(Write, false, false, Some(1)));
        assert!(!access_mode(Read, true, false, Some(1)));
        assert!(!access_mode(Read, true, false, None));
        assert!(access_mode(ReadWrite, false, false, Some(3)));
        assert!(access_mode(ReadWrite, false, true, Some(3)));
    }

    #[test]
    fn msl32_texture_call_classification() {
        let c = parse_call("air.sample_texture_2d_array.v4f32").unwrap();
        assert_eq!((c.op, c.dim, c.is_array), (TexCallOp::Sample, SamplerDim::D2, true));
        let c = parse_call("air.sample_texture_3d.v4f32").unwrap();
        assert_eq!((c.op, c.dim, c.is_array), (TexCallOp::Sample, SamplerDim::D3, false));
        let c = parse_call("air.sample_texture_cube.v4f32").unwrap();
        assert_eq!((c.op, c.dim, c.is_array), (TexCallOp::Sample, SamplerDim::Cube, false));
        let c = parse_call("air.sample_compare_depth_2d.f32").unwrap();
        assert_eq!((c.op, c.dim, c.is_depth), (TexCallOp::SampleCompare, SamplerDim::D2, true));
        let c = parse_call("air.read_texture_2d_ms.v4f32").unwrap();
        assert_eq!((c.op, c.dim, c.is_ms), (TexCallOp::Read, SamplerDim::Ms, true));
        let c = parse_call("air.gather_texture_2d_array.v4f32").unwrap();
        assert_eq!((c.op, c.dim, c.is_array), (TexCallOp::Gather, SamplerDim::D2, true));
        let c = parse_call("air.calculate_clamped_lod_texture_2d").unwrap();
        assert_eq!((c.op, c.dim), (TexCallOp::QueryLod, SamplerDim::D2));
        let c = parse_call("air.get_array_size_texture_2d_array").unwrap();
        assert_eq!((c.op, c.dim, c.is_array), (TexCallOp::QueryDim, SamplerDim::D2, true));
        let c = parse_call("air.get_num_samples_texture_2d_ms").unwrap();
        assert_eq!((c.op, c.dim, c.is_ms), (TexCallOp::QueryDim, SamplerDim::Ms, true));
    }

    #[test]
    fn captured_compute_operands_if_present() {
        let Some(build) = std::env::var_os("CARGO_TARGET_DIR") else {
            return;
        };
        let path = std::path::Path::new(&build).join("texture_compute.air");
        if !path.exists() {
            return;
        }
        let bytes = std::fs::read(path).unwrap();
        let module = crate::parse_air_module(&bytes).unwrap();
        let k = &module.kernels[0];
        let md = crate::metadata::parse_air_metadata(&bytes).unwrap();
        let ep = md.for_kernel(k).unwrap();
        let mut desc = ep.args[0].clone();
        desc.array_size = 2;
        assert!(handle(&desc).is_err());
        let mut count = 0;
        for i in k.blocks.iter().flat_map(|b| &b.instrs) {
            let Op::Call {
                callee_name: name,
                args,
                ..
            } = &i.kind
            else {
                continue;
            };
            if !name.contains("_texture_2d") {
                continue;
            }
            let check = |a: &[u32]| decode(k, ep, Stage::Compute, name, a);
            let (_, op) = check(args).unwrap();
            assert!(check(&args[1..]).is_err());
            let mut wrong = args.clone();
            match op {
                Texture::Write { .. } => wrong[3] = args[4], // nonzero store mip
                Texture::Read { .. } => wrong[1] = args[0],
                Texture::Sample { .. } => wrong[1] = args[0],
                Texture::Query { .. } => wrong[1] = args[0],
            }
            assert!(check(&wrong).is_err());
            count += 1;
        }
        assert_eq!(count, 6);
    }

    #[test]
    fn mps_wrapper_rejects_overwritten_texture_if_present() {
        let file="/System/Library/Frameworks/MetalPerformanceShaders.framework/Frameworks/MPSImage.framework/Resources/default.metallib";
        if !std::path::Path::new(file).exists() {
            return;
        }
        let bytes = std::fs::read(file).unwrap();
        let lib = crate::metallib::Metallib::parse(&bytes).unwrap();
        let Some(entry) = lib.entry_by_name("F7H") else {
            return;
        };
        let mut module = crate::parse_air_module(entry.bitcode).unwrap();
        let k = module.kernels.iter_mut().find(|k| k.name == "F7H").unwrap();
        let md = crate::metadata::parse_air_metadata(entry.bitcode).unwrap();
        let ep = md.for_kernel(k).unwrap();
        let mut valid = k.clone();
        fold_sample_wrapper(entry.bitcode, &mut valid, ep, &md.function_constants).unwrap();
        assert!(!valid
            .blocks
            .iter()
            .flat_map(|b| &b.instrs)
            .any(|i| matches!(i.kind, Op::Alloca { .. })));
        let instrs = &mut k.blocks[0].instrs;
        let at = instrs
            .iter()
            .position(|i| matches!(i.kind, Op::Store { .. }))
            .unwrap();
        instrs.insert(at, instrs[at].clone());
        assert!(fold_sample_wrapper(entry.bitcode, k, ep, &md.function_constants).is_err());
    }
}
