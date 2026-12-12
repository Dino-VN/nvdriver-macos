// SPDX-License-Identifier: MIT
//! Decode the AIR overloads observed in tools/texture_smoke.metal and fs_user.
use crate::{
    lower_air::Result,
    metadata::{AirArgDesc, AirEntryPoint, ArgSemantic as A},
    nir_ffi::{Stage, TextureOp},
    provenance::integer,
    AirAccess, AirConstant, AirInstrKind as Op, AirKernel, AirType as Ty,
};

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
    )
}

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
