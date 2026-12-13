// SPDX-License-Identifier: MIT
//! AIR stage semantics come from metadata.rs. Mesa slots are checked by nir_ffi.
use crate::{
    lower_air::{shape, Result},
    metadata::{
        AirArgDesc, AirEntryPoint, ArgSemantic as A, Interpolation as Mode,
        InterpolationLocation as At, OutputSemantic as O,
    },
    nir_ffi::*,
    AirType,
};

fn location(n: Option<u32>) -> Result<u8> {
    n.filter(|&n| n < 32)
        .map(|n| n as u8)
        .ok_or_else(|| "missing or invalid varying location".into())
}

fn scalar(ty: &AirType) -> Scalar {
    if ty.is_float_or_float_vec() {
        Scalar::Float
    } else {
        Scalar::Uint
    }
}

// Mesa nak_private.h::nak_attribute_attr_addr maps VERT_ATTRIB_GENERIC0 + i
// to generic attribute i. C597 fetch delivers 32-bit lanes, even for half/short.
pub(crate) fn vertex_input<'id>(
    b: &mut NirBuilder<'id>,
    arg: &AirArgDesc,
    attributes: &mut u32,
    floats: &mut u32,
) -> Result<NirDef<'id>> {
    let (bits, c) = shape(&arg.arg.ty)?;
    if !matches!(bits, 8 | 16 | 32) || arg.array_size != 1 {
        return Err("unsupported vertex attribute shape".into());
    }
    if arg.unused {
        return Ok(b.imm_raw(bits, &[0; 4][..c as usize]));
    }
    let index = location(arg.varying.location)?;
    let bit = 1u32 << index;
    if *attributes & bit != 0 {
        return Err(format!("duplicate vertex attribute {index}"));
    }
    *attributes |= bit;
    let ty = scalar(&arg.arg.ty);
    if ty == Scalar::Float {
        *floats |= bit;
    }
    let v = b.load_input(Slot::Attribute(index), 0, c, ty);
    Ok(if bits == 32 {
        v
    } else {
        b.convert(v, ty, ty, bits)
    })
}

pub(crate) fn input<'id>(b: &mut NirBuilder<'id>, arg: &AirArgDesc) -> Result<NirDef<'id>> {
    let (bits, c) = shape(&arg.arg.ty)?;
    let ty = scalar(&arg.arg.ty);
    Ok(match (b.stage(), arg.semantic) {
        (Stage::Vertex, A::VertexId) => b.vertex_id(),
        (Stage::Vertex, A::InstanceId) => b.instance_id(),
        (Stage::Vertex, A::BaseVertex) => b.base_vertex(),
        (Stage::Vertex, A::BaseInstance) => b.base_instance(),
        (Stage::Fragment, A::Position) => b.frag_coord(),
        (Stage::Fragment, A::SampleId) => b.sample_id(),
        (Stage::Fragment, A::SampleMask) => b.sample_mask_in(),
        (Stage::Fragment, A::PrimitiveId) => b.primitive_id(),
        (Stage::Fragment, A::PointCoord) => b.point_coord(),
        (Stage::Fragment, A::FrontFacing) => b.front_face(),
        (Stage::Fragment, A::ThreadIndexInSimdgroup) => b.subgroup_invocation(),
        (Stage::Fragment, A::ThreadsPerSimdgroup) => b.imm_uint(32),
        (Stage::Fragment, A::ThreadIndexInQuadgroup) => {
            let lane = b.subgroup_invocation();
            let mask = b.imm_uint(3);
            crate::lower_air::alu(b, "iand", &[lane, mask])?
        }
        (Stage::Fragment, A::ThreadsPerQuadgroup) => b.imm_uint(4),
        (Stage::Fragment, A::StageInput) if bits == 32 && !arg.interpolation_function => {
            let slot = Slot::Varying(location(arg.varying.location)?);
            if arg.interpolation == Mode::Flat {
                return Ok(b.load_input(slot, 0, c, ty));
            }
            if ty != Scalar::Float {
                return Err("interpolated input must be float".into());
            }
            let mode = if arg.interpolation == Mode::Smooth {
                Interpolation::Smooth
            } else {
                Interpolation::NoPerspective
            };
            let at = match arg.interpolation_location {
                At::Center => InterpolateAt::Pixel,
                At::Centroid => InterpolateAt::Centroid,
                At::Sample => InterpolateAt::Sample,
            };
            b.load_interpolated_input(slot, 0, c, mode, at)
        }
        _ => return Err(format!("unsupported graphics input {:?}", arg.semantic)),
    })
}

pub(crate) fn outputs<'id>(
    b: &mut NirBuilder<'id>,
    ep: &AirEntryPoint,
    ty: &AirType,
    values: &[NirDef<'id>],
) -> Result<()> {
    let fields = match ty {
        AirType::Struct { fields, .. } => fields.as_slice(),
        other => std::slice::from_ref(other),
    };
    if ep.outputs.len() != fields.len() || fields.len() != values.len() || fields.is_empty() {
        return Err("return value does not match AIR output metadata".into());
    }
    let mut used = Vec::new();
    for out in &ep.outputs {
        let index = out.field_index as usize;
        let ty = fields.get(index).ok_or("invalid AIR output field")?;
        let v = values[index];
        let scalar = scalar(ty);
        if shape(ty)? != (32, v.components())
            || v.bits() != 32
            || out.blend_index != 0
            || out.array_size.is_some()
        {
            return Err(format!("unsupported output field {index}"));
        }
        let slot = match (b.stage(), out.semantic) {
            (Stage::Vertex, O::Position) if v.components() == 4 && scalar == Scalar::Float => {
                Slot::Position
            }
            (Stage::Vertex, O::UserOutput) => Slot::Varying(location(out.varying.location)?),
            (Stage::Fragment, O::RenderTarget) if out.index < 8 => Slot::Color(out.index as u8),
            (Stage::Fragment, O::Depth) if v.components() == 1 && scalar == Scalar::Float => {
                Slot::Depth
            }
            (Stage::Fragment, O::SampleMask) if v.components() == 1 && scalar == Scalar::Uint => {
                Slot::SampleMask
            }
            _ => return Err(format!("unsupported AIR output {:?}", out.semantic)),
        };
        if used.contains(&slot) {
            return Err("duplicate AIR output slot".into());
        }
        used.push(slot);
        b.store_output(slot, 0, scalar, v, (1 << v.components()) - 1);
    }
    Ok(())
}
