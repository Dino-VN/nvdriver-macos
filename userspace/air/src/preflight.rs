// SPDX-License-Identifier: BSD-3-Clause
// Adapted from lzhoang2801/NVDriver, src/userspace/nvair2nir/src/nvair_preflight.cpp.
// BSD 3-Clause License
//
// Copyright (c) 2026, lzhoang2801
// All rights reserved.
//
// Redistribution and use in source and binary forms, with or without
// modification, are permitted provided that the following conditions are met:
//
// 1. Redistributions of source code must retain the above copyright notice, this
//    list of conditions and the following disclaimer.
//
// 2. Redistributions in binary form must reproduce the above copyright notice,
//    this list of conditions and the following disclaimer in the documentation
//    and/or other materials provided with the distribution.
//
// 3. Neither the name of the copyright holder nor the names of its
//    contributors may be used to endorse or promote products derived from
//    this software without specific prior written permission.
//
// THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
// AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
// IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
// DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
// FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
// DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
// SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
// CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
// OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
// OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

//! Offline AIR validation and typed checks for backend information absent
//! from AirKernel. The latter take logical values, never native Mesa layouts.

#![forbid(unsafe_code)]

use crate::ir::{
    AirArgKind, AirConstant, AirInstr, AirInstrKind as Op, AirKernel, AirModule, AirType,
};
use crate::provenance::{self, binding, integer, layout, operands, AddressSpace, Resource};
use std::collections::BTreeSet;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    UnsupportedTarget,
    UnsupportedStage,
    UnsupportedOpcode,
    UnsupportedIntrinsic,
    UnsupportedFeature,
    InvalidValue,
    InvalidControlFlow,
    InvalidBinding,
    ResourceLimit,
    InvalidDescriptor,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: Code,
    pub kernel: Option<String>,
    pub argument: Option<u32>,
    pub instruction: Option<(u32, usize)>,
    pub message: String,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(k) = &self.kernel {
            write!(f, "@{k} ")?;
        }
        if let Some(arg) = self.argument {
            write!(f, "argument {arg} ")?;
        }
        if let Some((block, i)) = self.instruction {
            write!(f, "bb{block} instruction {i} ")?;
        }
        f.write_str(&self.message)
    }
}
impl std::error::Error for Diagnostic {}

type Check = Result<(), Diagnostic>;

fn error(code: Code, msg: impl Into<String>) -> Diagnostic {
    Diagnostic {
        code,
        kernel: None,
        argument: None,
        instruction: None,
        message: msg.into(),
    }
}

use Code::*;

#[derive(Clone, Copy, Debug)]
pub struct Device {
    pub sm: u8,
    pub class_3d: u32,
    pub class_compute: u32,
    pub max_shared_kib: u16,
}

impl Default for Device {
    // nvair_nak_pipeline.cpp, SM75 device initialization.
    fn default() -> Self {
        Self {
            sm: 75,
            class_3d: 0xc597,
            class_compute: 0xc5c0,
            max_shared_kib: 64,
        }
    }
}

impl Device {
    fn check(self, graphics: bool, compute: bool) -> Check {
        if !matches!(self.sm, 75 | 80 | 86 | 89 | 100 | 120)
            || (graphics && self.class_3d < 0xc597)
            || (compute && self.class_compute < 0xc5c0)
        {
            return Err(error(
                UnsupportedTarget,
                format!("unsupported SM{} or GPU classes", self.sm),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Compute,
    Vertex,
    Fragment,
    Task,
    Mesh,
    Geometry,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ShaderInfo {
    pub workgroup: Option<[u32; 3]>,
    pub shared_bytes: u32,
    pub scratch_bytes: u32,
    pub task_payload_bytes: u32,
    pub clip_distances: u8,
    pub cull_distances: u8,
    pub io_lowered: bool,
}

fn threads([x, y, z]: [u32; 3]) -> Result<u32, Diagnostic> {
    x.checked_mul(y)
        .and_then(|xy| xy.checked_mul(z))
        .filter(|&n| n > 0 && n <= 1024 && z <= 64)
        .ok_or_else(|| {
            error(
                ResourceLimit,
                format!("invalid workgroup size [{x}, {y}, {z}]"),
            )
        })
}

pub fn validate_shader(device: Device, stage: Stage, info: &ShaderInfo, post_lower: bool) -> Check {
    device.check(true, true)?;
    if post_lower && !info.io_lowered {
        return Err(error(
            UnsupportedFeature,
            "shader I/O remains after lowering",
        ));
    }
    if info.shared_bytes > u32::from(u16::MAX).min(u32::from(device.max_shared_kib) * 1024) {
        return Err(error(
            ResourceLimit,
            "shared memory exceeds device or u16 limit",
        ));
    }
    if info.task_payload_bytes > u16::MAX.into() {
        return Err(error(ResourceLimit, "task payload exceeds u16 limit"));
    }
    if info.scratch_bytes > 16 << 20 {
        return Err(error(ResourceLimit, "scratch exceeds 16 MiB"));
    }
    if u16::from(info.clip_distances) + u16::from(info.cull_distances) > 8 {
        return Err(error(
            ResourceLimit,
            "clip and cull distances exceed eight planes",
        ));
    }
    if matches!(stage, Stage::Compute | Stage::Task | Stage::Mesh) {
        if let Some(size) = info.workgroup {
            threads(size)?;
        }
    }
    Ok(())
}

// nvair_preflight.cpp, nvair_validate_qmd_for_nak. The caller supplies the
// expected size from nak_qmd_size_B(dev) and the device's SM configuration.
#[derive(Clone, Copy, Debug, Default)]
pub struct ConstantBuffer {
    pub index: u32,
    pub address: u64,
    pub size: u32,
}

#[derive(Clone, Debug)]
pub struct Qmd<'a> {
    pub size: usize,
    pub expected_size: usize,
    pub crs_bytes: u32,
    pub slm_bytes: u32,
    pub barriers: u32,
    pub local: [u32; 3],
    pub grid: [u32; 3],
    pub max_warps_per_sm: u32,
    pub shared_kib_options: &'a [u16],
    pub shared_bytes: u32,
    pub program_address: u64,
    pub buffers: &'a [ConstantBuffer],
}

pub fn validate_qmd(device: Device, stage: Stage, q: &Qmd<'_>) -> Check {
    device.check(false, true)?;
    if stage != Stage::Compute || q.size == 0 || q.size != q.expected_size {
        return Err(error(
            InvalidDescriptor,
            "QMD requires compute and the device-specific buffer size",
        ));
    }
    let crs_limit = if device.class_compute >= 0xc6c0 {
        0
    } else {
        0xffffff & !0x1ff
    };
    let slm_limit = if device.sm >= 100 { 0xffff0 } else { 0xfffff0 };
    if q.crs_bytes > crs_limit || q.slm_bytes > slm_limit || q.barriers > 31 {
        return Err(error(
            ResourceLimit,
            "QMD call stack, local memory or barrier count out of range",
        ));
    }
    if threads(q.local)?.div_ceil(32) > q.max_warps_per_sm {
        return Err(error(ResourceLimit, "CTA exceeds available warps"));
    }
    if q.grid.contains(&0) || q.grid[1] > 65535 || q.grid[2] > 65535 {
        return Err(error(
            InvalidDescriptor,
            "zero or unrepresentable QMD grid dimension",
        ));
    }
    if q.shared_kib_options.is_empty() || q.shared_kib_options.iter().any(|n| n % 4 != 0) {
        return Err(error(
            InvalidDescriptor,
            "missing or misaligned shared memory configuration",
        ));
    }
    if q.shared_bytes > u32::from(device.max_shared_kib) * 1024
        || q.shared_bytes
            .checked_next_multiple_of(256)
            .is_none_or(|n| n > u32::from(*q.shared_kib_options.last().unwrap()) * 1024)
    {
        return Err(error(
            ResourceLimit,
            "QMD shared memory exceeds SM capacity",
        ));
    }
    if q.program_address & 255 != 0 {
        return Err(error(
            InvalidDescriptor,
            "program address must be 256-byte aligned",
        ));
    }
    if q.buffers.len() > 8 {
        return Err(error(ResourceLimit, "QMD supports eight constant buffers"));
    }
    for cb in q.buffers.iter().filter(|cb| cb.size != 0) {
        if cb.index >= 8
            || cb.size > 65536
            || cb.size & 15 != 0
            || (device.class_compute >= 0xcbc0 && cb.address & 63 != 0)
        {
            return Err(error(
                InvalidDescriptor,
                format!("invalid constant buffer descriptor {}", cb.index),
            ));
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Topology {
    Points,
    Lines,
    Triangles,
    LineStrip,
    TriangleStrip,
}
#[derive(Clone, Copy, Debug)]
pub enum Location {
    Builtin,
    Generic(u32),
    Depth,
    SampleMask,
    Color(u32),
}
#[derive(Clone, Copy, Debug)]
pub struct Io {
    pub output: bool,
    pub location: Location,
    pub component: u32,
    pub count: u32,
    pub blend_index: u32,
}

pub fn validate_sph(
    device: Device,
    stage: Stage,
    info: &ShaderInfo,
    topology: Option<Topology>,
    vertices: u32,
    primitives: u32,
    io: &[Io],
) -> Check {
    device.check(true, false)?;
    match stage {
        Stage::Compute => return Err(error(UnsupportedStage, "SPH requires a graphics stage")),
        Stage::Mesh
            if !matches!(
                topology,
                Some(Topology::Points | Topology::Lines | Topology::Triangles)
            ) || !(1..=256).contains(&vertices)
                || !(1..=512).contains(&primitives) =>
        {
            return Err(error(
                ResourceLimit,
                "invalid mesh topology or output counts",
            ))
        }
        Stage::Geometry
            if !matches!(
                topology,
                Some(Topology::Points | Topology::LineStrip | Topology::TriangleStrip)
            ) || vertices > 0xfff =>
        {
            return Err(error(
                ResourceLimit,
                "invalid geometry topology or vertex count",
            ))
        }
        _ => {}
    }
    if info.scratch_bytes > 0xfffff0
        || u16::from(info.clip_distances) + u16::from(info.cull_distances) > 8
    {
        return Err(error(
            ResourceLimit,
            "SPH scratch or clip/cull mask overflow",
        ));
    }
    if matches!(stage, Stage::Mesh | Stage::Task)
        && (info.shared_bytes > 65535.min(u32::from(device.max_shared_kib) * 1024)
            || (stage == Stage::Task && info.task_payload_bytes > 65535))
    {
        return Err(error(
            ResourceLimit,
            "SPH task or mesh memory exceeds target limit",
        ));
    }
    for x in io {
        let valid = if x.output && stage == Stage::Fragment {
            match x.location {
                Location::Depth | Location::SampleMask => x.blend_index == 0,
                Location::Color(rt) => x.blend_index < 2 && rt < 8 - x.blend_index,
                _ => false,
            }
        } else {
            !matches!(x.location, Location::Generic(32..))
        };
        if !valid || !(1..=4).contains(&x.count) || x.component > 4 - x.count {
            return Err(error(
                InvalidBinding,
                format!("invalid SPH I/O slot {:?}", x.location),
            ));
        }
    }
    Ok(())
}

// Shader checks shared between AIR calls and callers with lowered NIR facts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Atomic {
    Integer,
    Exchange,
    CompareExchange,
    FloatAdd,
    FloatMinMax,
}

pub fn validate_atomic(
    device: Device,
    stage: Stage,
    op: Atomic,
    shared: bool,
    swap: bool,
    lowered_nv: bool,
    shape: (u32, u32),
) -> Check {
    if swap != (op == Atomic::CompareExchange) {
        return Err(error(
            UnsupportedOpcode,
            "atomic swap must use compare-exchange",
        ));
    }
    if shared
        && stage != Stage::Compute
        && (lowered_nv || !matches!(stage, Stage::Task | Stage::Mesh))
    {
        return Err(error(
            UnsupportedStage,
            "shared atomic unavailable in this stage",
        ));
    }
    if op == Atomic::FloatMinMax && (shared || device.sm < 90) {
        return Err(error(
            UnsupportedFeature,
            "float atomic min/max requires global memory and SM90+",
        ));
    }
    let (bits, lanes) = shape;
    let valid = matches!(bits, 1 | 8 | 16 | 32 | 64)
        && (1..=16).contains(&lanes)
        && match op {
            Atomic::FloatAdd | Atomic::FloatMinMax => matches!(shape, (16, 2) | (32 | 64, 1)),
            Atomic::Exchange => matches!(bits * lanes, 32 | 64),
            _ => matches!(shape, (32 | 64, 1)),
        };
    if !valid {
        return Err(error(
            InvalidValue,
            format!("invalid atomic shape {lanes} x {bits} bits"),
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatrixType {
    F16,
    I8,
    U8,
    Other,
}
#[derive(Clone, Copy, Debug)]
pub enum Matrix {
    HighLevel,
    Transpose,
    LoadShared(u32),
    MulAdd {
        layout: u32,
        a: MatrixType,
        b: MatrixType,
        saturate: bool,
        dst_bits: u32,
    },
}

pub fn validate_matrix(device: Device, op: Matrix, post_lower: bool) -> Check {
    use MatrixType::*;
    let valid = device.sm >= 75
        && match op {
            Matrix::HighLevel => device.sm >= 80 && !post_lower,
            Matrix::Transpose => true,
            Matrix::LoadShared(count) => matches!(count, 1 | 2 | 4),
            Matrix::MulAdd {
                layout,
                a,
                b,
                saturate,
                dst_bits,
            } => {
                (device.sm >= 80 || matches!(layout, 0 | 3))
                    && match layout {
                        0..=2 => matches!(a, I8 | U8) && matches!(b, I8 | U8),
                        3 | 4 => a == F16 && b == F16 && !saturate && matches!(dst_bits, 16 | 32),
                        _ => false,
                    }
            }
        };
    if !valid {
        return Err(error(
            UnsupportedFeature,
            format!("unsupported cooperative matrix {op:?} on SM{}", device.sm),
        ));
    }
    Ok(())
}

// Mesa src/compiler/nir/nir.h defines NIR_MAX_VEC_COMPONENTS as 16.
pub(crate) fn shape(ty: &AirType) -> Option<(u32, u32)> {
    let (elem, lanes) = match ty {
        AirType::Vector {
            elem,
            len: len @ 1..=16,
        } => (elem.as_ref(), *len),
        _ => (ty, 1),
    };
    let bits = match elem {
        AirType::Int(n @ (1 | 8 | 16 | 32 | 64)) => *n,
        AirType::Half | AirType::BFloat => 16,
        AirType::Float => 32,
        AirType::Double => 64,
        _ => return None,
    };
    Some((bits, lanes))
}

fn valid_type(ty: &AirType) -> bool {
    match ty {
        AirType::Pointer { .. } => true,
        AirType::Struct { fields, .. } => fields.iter().all(valid_type),
        AirType::Array { elem, .. } => valid_type(elem),
        _ => shape(ty).is_some(),
    }
}

pub(crate) fn math_op(op: &str) -> &str {
    op.strip_prefix("fast_")
        .or_else(|| op.strip_prefix("precise_"))
        .unwrap_or(op)
}

// AIR names measured with tools/builtin_smoke.metal. NIR uses an extra
// underscore before the lane count (Mesa nir_opcodes.py).
pub(crate) fn pack_format(overload: &str) -> Option<(&'static str, u32, u32)> {
    let (fmt, ty) = overload.split_once('.')?;
    let (name, lanes) = match fmt {
        "unorm4x8" => ("unorm_4x8", 4),
        "snorm4x8" => ("snorm_4x8", 4),
        "unorm2x16" => ("unorm_2x16", 2),
        "snorm2x16" => ("snorm_2x16", 2),
        "half2x16" => ("half_2x16", 2),
        _ => return None,
    };
    let bits = match (lanes, ty) {
        (4, "v4f16") | (2, "v2f16") => 16,
        (4, "v4f32") | (2, "v2f32") => 32,
        _ => return None,
    };
    Some((name, bits, lanes))
}

fn call(
    k: &AirKernel,
    device: Device,
    stage: Stage,
    name: &str,
    args: &[u32],
    result: &AirType,
) -> Check {
    let unsupported = || {
        error(
            UnsupportedIntrinsic,
            format!("unsupported intrinsic or unlowered call @{name}"),
        )
    };
    let invalid = || error(InvalidValue, format!("invalid operands for @{name}"));
    let arg = |i: usize| {
        args.get(i)
            .and_then(|&v| k.values.get(v as usize))
            .map(|v| &v.ty)
            .ok_or_else(invalid)
    };
    if name == "air.get_read_sampler" && args.is_empty() {
        return Ok(());
    }
    if (name.starts_with("air.get_null_texture_") || name.starts_with("air.get_null_sampler"))
        && args.is_empty()
    {
        return Ok(());
    }
    if name.starts_with("air.is_null_texture_") && args.len() == 1 {
        return Ok(());
    }
    if name.starts_with("air.is_uniform") && args.len() == 1 {
        return if *result == AirType::Int(1) || arg(0)? == result {
            Ok(())
        } else {
            Err(invalid())
        };
    }
    if (name.starts_with("air.is_function_constant_defined")
        || name.starts_with("air.normalize_function_constant_predicate"))
        && args.len() == 1
    {
        return Ok(());
    }
    if provenance::marker(name) || name == "llvm.assume" {
        return Ok(());
    }
    let Some(air) = name.strip_prefix("air.") else {
        return match name {
            _ if name.starts_with("llvm.expect.") && args.len() == 2 => {
                if arg(0)? == result {
                    Ok(())
                } else {
                    Err(invalid())
                }
            }
            _ if [
                "llvm.umax.",
                "llvm.umin.",
                "llvm.smax.",
                "llvm.smin.",
                "llvm.uadd.sat.",
                "llvm.sadd.sat.",
                "llvm.usub.sat.",
                "llvm.ssub.sat.",
            ]
            .iter()
            .any(|p| name.starts_with(p)) =>
            {
                if args.len() == 2
                    && !result.is_float_or_float_vec()
                    && shape(result).is_some()
                    && arg(0)? == result
                    && arg(1)? == result
                {
                    Ok(())
                } else {
                    Err(invalid())
                }
            }
            _ if name.starts_with("llvm.fshl.") || name.starts_with("llvm.fshr.") => {
                if args.len() == 3
                    && !result.is_float_or_float_vec()
                    && shape(result).is_some()
                    && arg(0)? == result
                    && arg(1)? == result
                    && arg(2)? == result
                {
                    Ok(())
                } else {
                    Err(invalid())
                }
            }
            _ if ["llvm.abs.", "llvm.ctlz.", "llvm.cttz."]
                .iter()
                .any(|p| name.starts_with(p)) =>
            {
                if args.len() == 2
                    && !result.is_float_or_float_vec()
                    && shape(result).is_some()
                    && arg(0)? == result
                {
                    Ok(())
                } else {
                    Err(invalid())
                }
            }
            _ if name.starts_with("llvm.ctpop.") || name.starts_with("llvm.bitreverse.") => {
                if args.len() == 1
                    && !result.is_float_or_float_vec()
                    && shape(result).is_some()
                    && arg(0)? == result
                {
                    Ok(())
                } else {
                    Err(invalid())
                }
            }
            _ if name.starts_with("llvm.fma.") || name.starts_with("llvm.fmuladd.") => {
                if args.len() == 3
                    && result.is_float_or_float_vec()
                    && arg(0)? == result
                    && arg(1)? == result
                    && arg(2)? == result
                {
                    Ok(())
                } else {
                    Err(invalid())
                }
            }
            _ if ["llvm.memcpy.", "llvm.memmove.", "llvm.memset."]
                .iter()
                .any(|p| name.starts_with(p))
                && args.len() >= 3 =>
            {
                Ok(())
            }
            _ => Err(unsupported()),
        };
    };
    let op = air.split('.').next().unwrap_or_default();
    match op {
        "trace_ray"
        | "execute_callable"
        | "report_ray_intersection"
        | "terminate_ray"
        | "ignore_ray_intersection"
        | "load_ray_launch_id"
        | "load_ray_launch_size" => {
            return Err(error(
                UnsupportedFeature,
                format!("ray tracing is unsupported (@{name})"),
            ))
        }
        "discard_fragment" | "demote" | "terminate" => {
            if stage != Stage::Fragment {
                return Err(error(
                    UnsupportedStage,
                    format!("@{name} requires fragment stage"),
                ));
            }
            if op == "discard_fragment"
                && (air != op || !args.is_empty() || *result != AirType::Void)
            {
                return Err(invalid());
            }
            return Ok(());
        }
        "atomic_thread_fence" => {
            return Ok(());
        }
        "atomic" => {
            if air == "atomic.fence" || air.starts_with("atomic.fence.") {
                return Ok(());
            }
            let AirType::Pointer { addr_space, .. } = arg(0)? else {
                return Err(invalid());
            };
            let shared = *addr_space == 3 || name.contains(".local.");
            let mut tokens = air.split('.').skip(1);
            let operation = tokens
                .find(|s| {
                    matches!(
                        *s,
                        "load"
                            | "store"
                            | "xchg"
                            | "cmpxchg"
                            | "add"
                            | "sub"
                            | "min"
                            | "max"
                            | "and"
                            | "or"
                            | "xor"
                            | "fadd"
                            | "fmin"
                            | "fmax"
                    )
                })
                .ok_or_else(unsupported)?;
            if operation == "load" {
                return Ok(());
            }
            let ty = arg(if operation == "cmpxchg" { 2 } else { 1 })?;
            if operation == "store" {
                return Ok(());
            }
            let is_float = ty.is_float_or_float_vec()
                || matches!(operation, "fadd" | "fmin" | "fmax");
            let atomic = match (operation, is_float) {
                ("xchg", _) => Atomic::Exchange,
                ("cmpxchg", _) => Atomic::CompareExchange,
                ("add" | "sub" | "fadd", true) => Atomic::FloatAdd,
                // Lowered via native CAS loop on SM75 for both global & shared.
                ("min" | "max" | "fmin" | "fmax", true) => {
                    return validate_atomic(
                        device,
                        stage,
                        Atomic::CompareExchange,
                        shared,
                        true,
                        false,
                        shape(ty).ok_or_else(invalid)?,
                    );
                }
                (_, true) => return Err(unsupported()),
                _ => Atomic::Integer,
            };
            return validate_atomic(
                device,
                stage,
                atomic,
                shared,
                operation == "cmpxchg",
                false,
                shape(ty).ok_or_else(invalid)?,
            );
        }
        "simdgroup_matrix_8x8_init_filled"
        | "simdgroup_matrix_8x8_init_diag"
        | "simdgroup_matrix_8x8_load"
        | "simdgroup_matrix_8x8_store"
        | "simdgroup_matrix_8x8_multiply"
        | "simdgroup_matrix_8x8_multiply_accumulate" => {
            return validate_matrix(device, Matrix::HighLevel, false)
        }
        _ => {}
    }
    if matches!(
        air,
        "wg.barrier" | "threadgroup_barrier" | "simdgroup.barrier" | "simdgroup_barrier"
    ) {
        if stage != Stage::Compute {
            return Err(error(
                UnsupportedStage,
                "workgroup barrier outside compute stage",
            ));
        }
        return Ok(());
    }
    if air.starts_with("simd_") || air.starts_with("quad_") {
        return Ok(());
    }
    // air_lower_texture.cpp, parse_air_texture_call. Check whole dimension
    // tokens so an unknown texture operation cannot silently become 2D.
    let query = [
        "calculate_clamped_lod_",
        "calculate_unclamped_lod_",
        "compute_lod_",
    ]
    .iter()
    .any(|p| op.starts_with(p));
    let sample = [
        "sample_texture_",
        "sample_depth_",
        "sample_compare_",
        "gather_",
    ]
    .iter()
    .any(|p| op.starts_with(p));
    let dim = [
        "get_width",
        "get_height",
        "get_depth",
        "get_array_size",
        "get_num_mip_levels",
        "get_num_samples",
    ]
    .iter()
    .any(|p| op == *p || op.strip_prefix(p).is_some_and(|s| s.starts_with('_')));
    if query
        || sample
        || dim
        || ["read_texture_", "read_depth_", "write_texture_"]
            .iter()
            .any(|p| op.starts_with(p))
    {
        let has = |s| op.split('_').any(|v| v == s);
        if (!dim && !["1d", "2d", "3d", "cube", "buffer"].iter().any(|&d| has(d)))
            || (has("3d") && has("array"))
        {
            return Err(error(
                UnsupportedFeature,
                format!("unsupported texture dimension in @{name}"),
            ));
        }
        if query && stage != Stage::Fragment {
            return Err(error(UnsupportedStage, "LOD query requires fragment stage"));
        }
        let handle_ok = |t: &AirType| {
            matches!(t, AirType::Pointer { .. } | AirType::Int(32 | 64))
        };
        if !handle_ok(arg(0)?) {
            return Err(invalid());
        }
        if (sample || query)
            && (!handle_ok(arg(1)?)
                || !matches!(shape(arg(2)?), Some((_, 1..=4))))
        {
            return Err(invalid());
        }
        return Ok(());
    }
    // Math names and argument counts for builtins.rs, based on the captured AIR overloads.
    let math = math_op(op);
    let overload = air.split_once('.').map_or("", |(_, suffix)| suffix);
    let arity = match math {
        "any" | "all" => {
            let lanes = match overload {
                "v2i1" => 2,
                "v3i1" => 3,
                "v4i1" => 4,
                _ => return Err(invalid()),
            };
            if *result != AirType::Int(1) || shape(arg(0)?) != Some((1, lanes)) {
                return Err(invalid());
            }
            1
        }
        "dfdx" | "dfdy" | "fwidth" => {
            if stage != Stage::Fragment {
                return Err(error(
                    UnsupportedStage,
                    format!("@{name} requires fragment stage"),
                ));
            }
            if arg(0)? != result
                || !result.is_float_or_float_vec()
                || !matches!(shape(result), Some((16 | 32, 1..=4)))
            {
                return Err(invalid());
            }
            1
        }
        "isnan" | "isinf" | "isfinite" | "isnormal" => {
            let src = arg(0)?;
            let (_, lanes) = shape(src).ok_or_else(invalid)?;
            if !src.is_float_or_float_vec() || shape(result) != Some((1, lanes)) {
                return Err(invalid());
            }
            1
        }
        "clz" | "ctz" => {
            if overload.is_empty() || !matches!(args.len(), 1 | 2) || shape(result).is_none() {
                return Err(invalid());
            }
            return Ok(());
        }
        "convert" | "abs" | "fabs" | "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "sinh"
        | "cosh" | "tanh" | "asinh" | "acosh" | "atanh" | "erf" | "sqrt" | "rsqrt" | "exp"
        | "exp2" | "exp10" | "log" | "log2" | "log10" | "floor" | "ceil" | "trunc" | "rint"
        | "round" | "fract" | "sign" | "length" | "normalize" | "popcount" | "reverse_bits"
        | "saturate" | "recip" => 1,
        "min" | "max" | "fmin" | "fmax" | "minnum" | "maxnum" | "dot" | "distance" | "cross"
        | "atan2" | "step" | "pow" | "powr" | "divide" | "fmod" | "copysign" | "ldexp"
        | "mulhi" | "mul_hi" | "mul24" | "addsat" | "add_sat" | "subsat" | "sub_sat"
        | "rotate" => 2,
        "clamp" | "fclamp" | "fmin3" | "fmax3" | "fmedian3" | "fma" | "mad" | "mad24" | "mix"
        | "smoothstep" | "select" | "extract_bits" => 3,
        "insert_bits" => 4,
        "pack" | "unpack" => {
            let (_, bits, lanes) = pack_format(overload).ok_or_else(unsupported)?;
            let (packed, vector) = if math == "pack" {
                (result, arg(0)?)
            } else {
                (arg(0)?, result)
            };
            if *packed != AirType::Int(32)
                || !vector.is_float_or_float_vec()
                || shape(vector) != Some((bits, lanes))
            {
                return Err(invalid());
            }
            1
        }
        _ => return Err(unsupported()),
    };
    if overload.is_empty() || args.len() != arity || shape(result).is_none() {
        return Err(invalid());
    }
    Ok(())
}

fn check_instruction(k: &AirKernel, device: Device, stage: Stage, ins: &AirInstr) -> Check {
    let ty = &ins.result_ty;
    let get = |id: u32| {
        k.values
            .get(id as usize)
            .ok_or_else(|| error(InvalidValue, format!("missing SSA value %{id}")))
    };
    for id in operands(&ins.kind) {
        let value = get(id)?;
        if matches!(value.constant, Some(AirConstant::Unsupported(_))) || !valid_type(&value.ty) {
            return Err(error(InvalidValue, format!("unsupported SSA source %{id}")));
        }
    }
    if let Some(id) = ins.result_id {
        if &get(id)?.ty != ty || !valid_type(ty) {
            return Err(error(InvalidValue, format!("invalid SSA definition %{id}")));
        }
    } else if *ty != AirType::Void {
        return Err(error(InvalidValue, "missing SSA result ID"));
    }
    match &ins.kind {
        Op::Unknown { record_code, .. } => {
            return Err(error(
                UnsupportedOpcode,
                format!("unknown AIR instruction record {record_code}"),
            ))
        }
        Op::BinOp {
            opcode, lhs, rhs, ..
        } => {
            if *opcode > 12 || (ty.is_float_or_float_vec() && !matches!(opcode, 0..=2 | 4 | 6)) {
                return Err(error(
                    UnsupportedOpcode,
                    format!("unsupported binary opcode {opcode}"),
                ));
            }
            if shape(ty).is_none()
                || &get(*lhs)?.ty != ty
                || &get(*rhs)?.ty != ty
                || (*opcode == 0 && matches!(shape(ty), Some((1, _))))
            {
                return Err(error(
                    InvalidValue,
                    "invalid binary operand or result shape",
                ));
            }
        }
        Op::FNeg { src, .. } | Op::Freeze { src } => {
            if &get(*src)?.ty != ty
                || shape(ty).is_none()
                || (matches!(ins.kind, Op::FNeg { .. }) && !ty.is_float_or_float_vec())
            {
                return Err(error(InvalidValue, "invalid unary operand or result"));
            }
        }
        Op::Cast { opcode: 13.., .. } => {
            return Err(error(UnsupportedOpcode, "unsupported cast opcode"))
        }
        Op::ICmp { pred, .. } if !(32..=41).contains(pred) => {
            return Err(error(
                UnsupportedOpcode,
                "invalid integer comparison predicate",
            ))
        }
        Op::FCmp { pred: 16.., .. } => {
            return Err(error(
                UnsupportedOpcode,
                "invalid floating comparison predicate",
            ))
        }
        Op::Br {
            true_bb,
            false_bb,
            cond,
        } => {
            if !k.blocks.iter().any(|b| b.id == *true_bb)
                || false_bb.is_some_and(|id| !k.blocks.iter().any(|b| b.id == id))
                || false_bb.is_some() != cond.is_some()
                || cond.is_some_and(|id| k.values[id as usize].ty != AirType::Int(1))
            {
                return Err(error(
                    InvalidControlFlow,
                    "invalid branch target or condition",
                ));
            }
        }
        Op::Switch {
            selector,
            default,
            cases,
        } => {
            let AirType::Int(bits) = get(*selector)?.ty else {
                return Err(error(InvalidControlFlow, "invalid switch selector"));
            };
            let valid = |id: u32| k.blocks.get(id as usize).is_some_and(|b| b.id == id);
            if !valid(*default)
                || cases
                    .iter()
                    .any(|&(key, bb)| !valid(bb) || (bits < 64 && key >= 1u64 << bits))
            {
                return Err(error(InvalidControlFlow, "invalid switch target or case"));
            }
        }
        Op::Phi { incoming } => {
            if incoming.is_empty()
                || incoming.iter().any(|&(v, b)| {
                    !k.blocks.iter().any(|bb| bb.id == b) || &k.values[v as usize].ty != ty
                })
            {
                return Err(error(
                    InvalidControlFlow,
                    "invalid PHI input or predecessor",
                ));
            }
        }
        Op::Load { ptr, align, .. } | Op::Store { ptr, align, .. } => {
            let AirType::Pointer { addr_space, .. } = get(*ptr)?.ty else {
                return Err(error(InvalidValue, "memory address is not a pointer"));
            };
            if addr_space == 2 && matches!(ins.kind, Op::Store { .. }) {
                return Err(error(UnsupportedFeature, "store to constant address space"));
            }
            if *align != 0 && !align.is_power_of_two() {
                return Err(error(InvalidValue, "invalid memory alignment"));
            }
        }
        Op::Call {
            callee_name, args, ..
        } => call(k, device, stage, callee_name, args, ty)?,
        _ => {}
    }
    Ok(())
}

fn allocate(total: &mut u32, size: u32, align: u32) -> Check {
    if size == 0 || !align.is_power_of_two() {
        return Err(error(InvalidValue, "zero-sized or misaligned allocation"));
    }
    *total = total
        .checked_next_multiple_of(align)
        .and_then(|base| base.checked_add(size))
        .ok_or_else(|| error(ResourceLimit, "allocation size overflow"))?;
    Ok(())
}

/// Validate one entry in source order. The first failure carries its argument
/// index or (block ID, instruction index). Use validate_shader with actual
/// backend totals to include dynamic threadgroup storage and fixed group sizes.
pub fn validate_kernel(k: &AirKernel, device: Device) -> Check {
    validate_entry(k, device, None)
}

// The legacy IR view has only single-output tags. A reflected entry supplies
// stage inputs and per-field output semantics checked in lower_graphics.rs.
pub(crate) fn validate_entry(
    k: &AirKernel,
    device: Device,
    entry: Option<&crate::metadata::AirEntryPoint>,
) -> Check {
    check_kernel(k, device, entry).map_err(|mut e| {
        e.kernel = Some(k.name.clone());
        e
    })
}

fn check_kernel(
    k: &AirKernel,
    device: Device,
    entry: Option<&crate::metadata::AirEntryPoint>,
) -> Check {
    device.check(true, true)?;
    let stage = match k.stage {
        0 => Stage::Compute,
        1 => Stage::Vertex,
        2 => Stage::Fragment,
        _ => {
            return Err(error(
                UnsupportedStage,
                format!("unsupported AIR stage {}", k.stage),
            ))
        }
    };
    if k.output_kind != k.stage && entry.is_none() {
        return Err(error(UnsupportedFeature, "unsupported AIR output shape"));
    }
    if k.blocks.is_empty() {
        return Err(error(InvalidControlFlow, "empty entry point"));
    }
    let mut ids = BTreeSet::new();
    let mut bindings = BTreeSet::new();
    for arg in &k.args {
        let mut check = || -> Check {
            if !ids.insert(arg.value_id)
                || k.values
                    .get(arg.value_id as usize)
                    .is_none_or(|v| v.ty != arg.ty)
                || !valid_type(&arg.ty)
            {
                return Err(error(InvalidValue, "invalid or duplicate argument value"));
            }
            if let Some((kind, space)) = binding(arg) {
                // nvair2nir.h, NV_ROOT_CBUF_MAX_* and NVAIR_MAX_BINDINGS.
                let limit = match kind {
                    Resource::Buffer | Resource::Threadgroup => 31,
                    Resource::Texture => 128,
                    Resource::Sampler => 16,
                };
                let dup = !bindings.insert((kind, arg.buffer_index))
                    && !(entry.is_some() && kind == Resource::Buffer);
                if arg.buffer_index >= limit || dup || bindings.len() > 64 {
                    return Err(error(
                        InvalidBinding,
                        format!(
                            "duplicate or out-of-range {kind:?} binding {}",
                            arg.buffer_index
                        ),
                    ));
                }
                if matches!(
                    space,
                    AddressSpace::Other(_) | AddressSpace::ObjectPayload | AddressSpace::Mesh
                ) || (kind == Resource::Threadgroup && stage != Stage::Compute)
                {
                    return Err(error(
                        UnsupportedFeature,
                        format!("unsupported resource space {space:?}"),
                    ));
                }
                if arg.type_align != 0 && !arg.type_align.is_power_of_two() {
                    return Err(error(InvalidBinding, "invalid argument alignment"));
                }
            } else {
                let expected = match arg.kind {
                    AirArgKind::VertexId | AirArgKind::InstanceId => Stage::Vertex,
                    AirArgKind::FragmentPosition => Stage::Fragment,
                    AirArgKind::ThreadIndexInSimdgroup
                    | AirArgKind::ThreadsPerSimdgroup
                    | AirArgKind::ThreadIndexInQuadgroup
                    | AirArgKind::ThreadsPerQuadgroup
                        if matches!(stage, Stage::Compute | Stage::Fragment) =>
                    {
                        stage
                    }
                    AirArgKind::Unknown
                        if entry.is_some_and(|ep| {
                            ep.args.iter().any(|a| {
                                a.arg.value_id == arg.value_id
                                    && a.semantic != crate::metadata::ArgSemantic::Unknown
                            })
                        }) =>
                    {
                        stage
                    }
                    AirArgKind::Unknown => {
                        return Err(error(UnsupportedFeature, "unresolved argument semantics"))
                    }
                    _ => Stage::Compute,
                };
                if stage != expected {
                    return Err(error(UnsupportedStage, "builtin unavailable in this stage"));
                }
            }
            Ok(())
        };
        check().map_err(|mut e| {
            e.argument = Some(arg.arg_index);
            e
        })?;
    }
    let mut info = ShaderInfo::default();
    let mut blocks = BTreeSet::new();
    for block in &k.blocks {
        if !blocks.insert(block.id) || block.instrs.is_empty() {
            return Err(error(
                InvalidControlFlow,
                format!("empty or duplicate block {}", block.id),
            ));
        }
        for (i, ins) in block.instrs.iter().enumerate() {
            let mut check = || -> Check {
                check_instruction(k, device, stage, ins)?;
                if ins.result_id.is_some_and(|id| !ids.insert(id)) {
                    return Err(error(InvalidValue, "duplicate SSA result"));
                }
                if ins.kind.is_terminator()
                    != (i + 1 == block.instrs.len())
                {
                    return Err(error(
                        InvalidControlFlow,
                        "block must end in exactly one terminator",
                    ));
                }
                if let Op::Alloca { count, align } = ins.kind {
                    let AirType::Pointer {
                        pointee,
                        addr_space: 0,
                    } = &ins.result_ty
                    else {
                        return Err(error(InvalidValue, "alloca requires private pointer"));
                    };
                    let count = integer(k, count)
                        .and_then(|n| u32::try_from(n).ok())
                        .ok_or_else(|| error(UnsupportedFeature, "dynamic alloca"))?;
                    let (size, a) =
                        layout(pointee).ok_or_else(|| error(InvalidValue, "unsized alloca"))?;
                    allocate(
                        &mut info.scratch_bytes,
                        size.checked_mul(count)
                            .ok_or_else(|| error(ResourceLimit, "alloca size overflow"))?,
                        if align == 0 { a } else { align },
                    )?;
                }
                Ok(())
            };
            check().map_err(|mut e| {
                e.instruction = Some((block.id, i));
                e
            })?;
        }
    }
    let provenance = provenance::analyze(k);
    let mut globals = BTreeSet::new();
    for id in k
        .blocks
        .iter()
        .flat_map(|b| &b.instrs)
        .flat_map(|ins| operands(&ins.kind))
    {
        if let Some(p) = provenance.get(id) {
            globals.extend(p.roots.iter().copied());
        }
    }
    for id in globals {
        let v = &k.values[id as usize];
        if let (
            Some(g),
            AirType::Pointer {
                addr_space: 3,
                pointee,
            },
        ) = (&v.global, &v.ty)
        {
            let (size, align) =
                layout(pointee).ok_or_else(|| error(InvalidValue, "unsized shared global"))?;
            allocate(&mut info.shared_bytes, size, align.max(g.align))?;
        }
    }
    validate_shader(device, stage, &info, false)
}

pub fn validate_module(module: &AirModule, device: Device) -> Check {
    if module.kernels.is_empty() {
        return Err(error(InvalidControlFlow, "AIR module has no entry points"));
    }
    for k in &module.kernels {
        validate_kernel(k, device)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{AirAccess, AirArg, AirBlock, AirInstr, AirValue};
    fn arg(id: u32, kind: AirArgKind, space: u32) -> AirArg {
        AirArg {
            arg_index: id,
            value_id: id,
            kind,
            buffer_index: id,
            address_space: space,
            access: AirAccess::Read,
            type_size: 4,
            type_align: 4,
            ty: AirType::Pointer {
                pointee: Box::new(AirType::Int(32)),
                addr_space: space,
            },
            name: String::new(),
            type_name: String::new(),
        }
    }
    fn k(kind: Op) -> AirKernel {
        AirKernel {
            name: "test".into(),
            stage: 0,
            output_kind: 0,
            func_value_id: 0,
            args: vec![],
            blocks: vec![AirBlock {
                id: 0,
                instrs: vec![
                    AirInstr {
                        result_id: None,
                        result_ty: AirType::Void,
                        kind,
                    },
                    AirInstr {
                        result_id: None,
                        result_ty: AirType::Void,
                        kind: Op::Ret { val: None },
                    },
                ],
            }],
            values: vec![AirValue::ssa(AirType::Int(32)); 8],
            mesh_info: None,
        }
    }
    #[test]
    fn rejects_bad_target() {
        let d = Device {
            sm: 74,
            ..Device::default()
        };
        assert_eq!(
            validate_kernel(&k(Op::Ret { val: None }), d)
                .unwrap_err()
                .code,
            UnsupportedTarget
        );
    }
    #[test]
    fn rejects_unknown_opcode() {
        assert_eq!(
            validate_kernel(
                &k(Op::BinOp {
                    opcode: 99,
                    lhs: 0,
                    rhs: 1,
                    flags: 0
                }),
                Device::default()
            )
            .unwrap_err()
            .code,
            UnsupportedOpcode
        );
    }
    #[test]
    fn rejects_ray_feature() {
        assert_eq!(
            validate_kernel(
                &k(Op::Call {
                    callee_name: "air.trace_ray".into(),
                    args: vec![],
                    flags: 0
                }),
                Device::default()
            )
            .unwrap_err()
            .code,
            UnsupportedFeature
        );
    }
    #[test]
    fn rejects_bad_qmd() {
        let mut q = Qmd {
            size: 1,
            expected_size: 2,
            crs_bytes: 0,
            slm_bytes: 0,
            barriers: 0,
            local: [1, 1, 1],
            grid: [1, 1, 1],
            max_warps_per_sm: 1,
            shared_kib_options: &[32],
            shared_bytes: 0,
            program_address: 0,
            buffers: &[],
        };
        assert_eq!(
            validate_qmd(Device::default(), Stage::Compute, &q)
                .unwrap_err()
                .code,
            InvalidDescriptor
        );
        q.size = 2;
        let check = |q: &Qmd| validate_qmd(Device::default(), Stage::Compute, q);
        check(&q).unwrap();
        q.grid[2] = 65536;
        assert!(check(&q).is_err());
        q.grid[2] = 1;
        q.local[0] = 33;
        assert!(check(&q).is_err());
        q.max_warps_per_sm = 2;
        q.crs_bytes = 0xfffe00;
        check(&q).unwrap();
        q.crs_bytes += 1;
        assert!(check(&q).is_err());
        q.crs_bytes = 0;
        q.buffers = &[ConstantBuffer {
            address: 0,
            size: 17,
            index: 0,
        }];
        assert!(check(&q).is_err());
    }
    #[test]
    fn atomic_shapes_and_matrix() {
        assert!(validate_atomic(
            Device::default(),
            Stage::Compute,
            Atomic::Integer,
            false,
            false,
            false,
            (32, 1)
        )
        .is_ok());
        assert!(validate_atomic(
            Device::default(),
            Stage::Compute,
            Atomic::FloatMinMax,
            false,
            false,
            false,
            (32, 1)
        )
        .is_err());
        assert!(validate_matrix(Device::default(), Matrix::LoadShared(3), false).is_err());
    }
    #[test]
    fn binding_limits() {
        let mut kk = k(barrier());
        let mut a = arg(0, AirArgKind::Buffer, 1);
        a.buffer_index = 31;
        kk.values[0].ty = a.ty.clone();
        kk.args.push(a);
        assert_eq!(
            validate_kernel(&kk, Device::default()).unwrap_err().code,
            InvalidBinding
        );
    }
    fn barrier() -> Op {
        Op::Call {
            callee_name: "air.wg.barrier".into(),
            args: vec![0, 1],
            flags: 0,
        }
    }

    fn builtin(stage: Stage, name: &str, inputs: &[AirType], result: AirType) -> Check {
        let mut kernel = k(barrier());
        kernel.values = inputs.iter().cloned().map(AirValue::ssa).collect();
        let ids: Vec<_> = (0..inputs.len() as u32).collect();
        call(&kernel, Device::default(), stage, name, &ids, &result)
    }

    fn vector(elem: AirType, len: u32) -> AirType {
        AirType::Vector {
            elem: Box::new(elem),
            len,
        }
    }

    #[test]
    fn boolean_reductions_require_matching_i1_vectors() {
        use AirType::Int;
        for name in [
            "air.any.v4i1",
            "air.all.v4i1",
            "air.any.v3i1",
            "air.all.v2i1",
        ] {
            let lanes = if name.ends_with("v4i1") {
                4
            } else if name.ends_with("v3i1") {
                3
            } else {
                2
            };
            for stage in [Stage::Fragment, Stage::Vertex] {
                builtin(stage, name, &[vector(Int(1), lanes)], Int(1)).unwrap();
                assert!(builtin(stage, name, &[vector(Int(32), lanes)], Int(1)).is_err());
                assert!(builtin(stage, name, &[vector(Int(1), lanes)], Int(32)).is_err());
                assert!(builtin(stage, name, &[], Int(1)).is_err());
            }
        }
        assert!(builtin(
            Stage::Fragment,
            "air.any.v4i1",
            &[vector(Int(1), 3)],
            Int(1)
        )
        .is_err());
    }

    #[test]
    fn discard_and_derivatives_are_fragment_only() {
        use AirType::{Float, Void};
        let discard = "air.discard_fragment";
        builtin(Stage::Fragment, discard, &[], Void).unwrap();
        assert!(builtin(Stage::Fragment, discard, &[Float], Void).is_err());
        assert!(builtin(Stage::Fragment, discard, &[], Float).is_err());
        assert_eq!(
            builtin(Stage::Vertex, discard, &[], Void).unwrap_err().code,
            UnsupportedStage
        );
        for name in ["air.dfdx.f32", "air.dfdy.f32", "air.fwidth.f32"] {
            builtin(Stage::Fragment, name, &[Float], Float).unwrap();
            assert_eq!(
                builtin(Stage::Vertex, name, &[Float], Float)
                    .unwrap_err()
                    .code,
                UnsupportedStage
            );
        }
    }

    #[test]
    fn renderbox_fmuladd_requires_matching_float_operands() {
        use AirType::{Float, Half};
        let check = |args: &[AirType]| builtin(Stage::Vertex, "llvm.fmuladd.f32", args, Float);
        check(&[Float, Float, Float]).unwrap();
        assert!(check(&[Float, Float, Half]).is_err());
        assert!(check(&[Float, Float]).is_err());
    }

    #[test]
    fn quartzcore_math_conversions_and_packing() {
        use AirType::{Float, Half, Int};
        let fs = Stage::Fragment;
        builtin(fs, "air.convert.u.i1.f.f32", &[Float], Int(1)).unwrap();
        builtin(
            fs,
            "air.convert.f.v3f16.u.v3i1",
            &[vector(Int(1), 3)],
            vector(Half, 3),
        )
        .unwrap();
        builtin(fs, "air.fmax3.f16", &[Half, Half, Half], Half).unwrap();
        assert!(builtin(fs, "air.fmax3.f16", &[Half, Half], Half).is_err());
        for name in [
            "air.fast_pow.f32",
            "air.powr.f32",
            "air.atan2.f32",
            "air.step.f32",
        ] {
            builtin(fs, name, &[Float, Float], Float).unwrap();
            assert!(builtin(fs, name, &[Float], Float).is_err());
        }
        for name in [
            "air.isnan.f32",
            "air.isinf.f32",
            "air.isfinite.f32",
            "air.isnormal.f32",
        ] {
            builtin(fs, name, &[Float], Int(1)).unwrap();
            assert!(builtin(fs, name, &[Float], Float).is_err());
        }
        builtin(fs, "air.unpack.unorm4x8.v4f16", &[Int(32)], vector(Half, 4)).unwrap();
        builtin(fs, "air.pack.snorm2x16.v2f32", &[vector(Float, 2)], Int(32)).unwrap();
        assert!(builtin(
            fs,
            "air.unpack.unorm4x8.v4f16",
            &[Int(32)],
            vector(Float, 4)
        )
        .is_err());
        assert!(builtin(fs, "air.pack.other.v4f32", &[vector(Float, 4)], Int(32)).is_err());
    }

    #[test]
    fn reports_site_and_rejects_unrecognized_air() {
        validate_kernel(&k(barrier()), Device::default()).unwrap();
        for (name, code) in [
            ("air.fake_op", UnsupportedIntrinsic),
            ("llvm.unknown", UnsupportedIntrinsic),
            ("air.discard_fragment", UnsupportedStage),
            ("air.read_texture_3d_array.v4f32", UnsupportedFeature),
        ] {
            let kernel = k(Op::Call {
                callee_name: name.into(),
                args: vec![],
                flags: 0,
            });
            let d = validate_kernel(&kernel, Device::default()).unwrap_err();
            assert_eq!((d.code, d.instruction), (code, Some((0, 0))));
            assert!(d.to_string().contains("@test bb0 instruction 0"));
        }
    }

    #[test]
    fn validates_distinct_namespaces_and_duplicate_slots() {
        let mut kernel = k(barrier());
        for (id, kind, space) in [
            (0, AirArgKind::Texture, 1),
            (1, AirArgKind::Sampler, 2),
            (2, AirArgKind::Buffer, 1),
            (3, AirArgKind::Buffer, 3),
        ] {
            let mut a = arg(id, kind, space);
            a.buffer_index = 0;
            kernel.values[id as usize].ty = a.ty.clone();
            kernel.args.push(a);
        }
        validate_kernel(&kernel, Device::default()).unwrap();
        kernel.args[3].address_space = 1;
        let d = validate_kernel(&kernel, Device::default()).unwrap_err();
        assert_eq!((d.code, d.argument), (InvalidBinding, Some(3)));
    }

    #[test]
    fn validates_memory_and_workgroup_boundaries() {
        let mut info = ShaderInfo {
            workgroup: Some([4, 4, 64]),
            shared_bytes: 65535,
            scratch_bytes: 16 << 20,
            ..Default::default()
        };
        let check = |s: &ShaderInfo| validate_shader(Device::default(), Stage::Compute, s, false);
        check(&info).unwrap();
        assert!(validate_shader(Device::default(), Stage::Compute, &info, true).is_err());
        info.shared_bytes += 1;
        assert!(check(&info).is_err());
        info.shared_bytes = 0;
        for size in [
            [0, 1, 1],
            [1, 1, 65],
            [1025, 1, 1],
            [u32::MAX, u32::MAX, 32],
        ] {
            info.workgroup = Some(size);
            assert!(check(&info).is_err());
        }
    }

    #[test]
    fn checks_fragment_locations_and_mesh_counts() {
        let check = |slot| {
            validate_sph(
                Device::default(),
                Stage::Fragment,
                &ShaderInfo::default(),
                None,
                0,
                0,
                &[slot],
            )
        };
        let mut slot = Io {
            output: true,
            location: Location::Color(6),
            component: 0,
            count: 4,
            blend_index: 1,
        };
        check(slot).unwrap();
        slot.location = Location::Color(7);
        assert!(check(slot).is_err());
        slot.location = Location::Depth;
        assert!(check(slot).is_err());
        slot.blend_index = 0;
        slot.component = u32::MAX;
        assert!(check(slot).is_err());
        assert!(validate_sph(
            Device::default(),
            Stage::Mesh,
            &ShaderInfo::default(),
            Some(Topology::Triangles),
            257,
            1,
            &[]
        )
        .is_err());
    }

    #[test]
    fn rejects_invalid_operands_and_control_flow() {
        for (op, code) in [
            (
                Op::Ret {
                    val: Some(u32::MAX),
                },
                InvalidValue,
            ),
            (
                Op::Br {
                    true_bb: 4,
                    false_bb: None,
                    cond: None,
                },
                InvalidControlFlow,
            ),
            (
                Op::Unknown {
                    record_code: 27,
                    ops: vec![],
                },
                UnsupportedOpcode,
            ),
            (Op::Phi { incoming: vec![] }, InvalidControlFlow),
        ] {
            assert_eq!(
                validate_kernel(&k(op), Device::default()).unwrap_err().code,
                code
            );
        }
        let mut kernel = k(barrier());
        kernel.values[0].ty = AirType::Int(7);
        assert_eq!(
            validate_kernel(&kernel, Device::default())
                .unwrap_err()
                .code,
            InvalidValue
        );
    }

    #[test]
    fn alloca_count_is_a_value_id_and_size_is_checked() {
        let mut kernel = k(Op::Alloca { count: 0, align: 4 });
        kernel.values[0].constant = Some(AirConstant::Int(2));
        let ty = AirType::Pointer {
            pointee: Box::new(AirType::Int(32)),
            addr_space: 0,
        };
        kernel.values[1].ty = ty.clone();
        let ins = &mut kernel.blocks[0].instrs[0];
        ins.result_ty = ty;
        ins.result_id = Some(1);
        validate_kernel(&kernel, Device::default()).unwrap();
        kernel.values[0].constant = Some(AirConstant::Int(i64::from(u32::MAX)));
        assert_eq!(
            validate_kernel(&kernel, Device::default())
                .unwrap_err()
                .code,
            ResourceLimit
        );
    }

    #[test]
    fn lowered_matrix_and_atomic_features() {
        let sm80 = Device {
            sm: 80,
            ..Device::default()
        };
        validate_matrix(sm80, Matrix::HighLevel, false).unwrap();
        assert!(validate_matrix(sm80, Matrix::HighLevel, true).is_err());
        let mma = Matrix::MulAdd {
            layout: 4,
            a: MatrixType::F16,
            b: MatrixType::F16,
            saturate: false,
            dst_bits: 32,
        };
        validate_matrix(sm80, mma, true).unwrap();
        assert!(validate_matrix(Device::default(), mma, true).is_err());
        assert!(validate_atomic(
            sm80,
            Stage::Fragment,
            Atomic::Integer,
            true,
            false,
            false,
            (32, 1)
        )
        .is_err());
        assert!(validate_atomic(
            sm80,
            Stage::Compute,
            Atomic::CompareExchange,
            false,
            false,
            false,
            (32, 1)
        )
        .is_err());
        validate_atomic(
            sm80,
            Stage::Compute,
            Atomic::FloatAdd,
            true,
            false,
            false,
            (16, 2),
        )
        .unwrap();
    }

    #[test]
    fn msl32_bfloat_simd_atomics_and_math_preflight() {
        assert_eq!(shape(&AirType::BFloat), Some((16, 1)));
        assert_eq!(
            shape(&AirType::Vector {
                elem: Box::new(AirType::BFloat),
                len: 4
            }),
            Some((16, 4))
        );
        assert!(AirType::BFloat.is_float_or_float_vec());
        assert!(AirType::BFloat.is_bfloat_or_bfloat_vec());
        assert_eq!(AirType::BFloat.storage_layout(), Some((2, 2)));

        let mut kernel = k(Op::Call {
            callee_name: "air.atomic_thread_fence".into(),
            args: vec![0, 1, 2],
            flags: 0,
        });
        validate_kernel(&kernel, Device::default()).unwrap();

        // Float atomic min/max AIR calls are accepted on SM75 (lowered via CAS loop).
        kernel.values[0] = AirValue::ssa(AirType::Pointer {
            pointee: Box::new(AirType::Float),
            addr_space: 1,
        });
        kernel.values[1] = AirValue::ssa(AirType::Float);
        kernel.blocks[0].instrs[0] = AirInstr {
            result_id: Some(7),
            result_ty: AirType::Float,
            kind: Op::Call {
                callee_name: "air.atomic.global.fmin.f32".into(),
                args: vec![0, 1],
                flags: 0,
            },
        };
        kernel.values[7] = AirValue::ssa(AirType::Float);
        validate_kernel(&kernel, Device::default()).unwrap();

        // 2-argument air.clz.i64 and MSL 3.2 hyperbolic/erf/bitops
        kernel.values[2] = AirValue::ssa(AirType::Int(64));
        kernel.values[3] = AirValue::ssa(AirType::Int(1));
        kernel.values[7] = AirValue::ssa(AirType::Int(64));
        kernel.blocks[0].instrs[0] = AirInstr {
            result_id: Some(7),
            result_ty: AirType::Int(64),
            kind: Op::Call {
                callee_name: "air.clz.i64".into(),
                args: vec![2, 3],
                flags: 0,
            },
        };
        validate_kernel(&kernel, Device::default()).unwrap();

        kernel.values[7] = AirValue::ssa(AirType::Float);
        for name in [
            "air.fast_sinh.f32",
            "air.fast_cosh.f32",
            "air.fast_tanh.f32",
            "air.fast_asinh.f32",
            "air.fast_acosh.f32",
            "air.fast_atanh.f32",
            "air.erf.f32",
        ] {
            kernel.blocks[0].instrs[0] = AirInstr {
                result_id: Some(7),
                result_ty: AirType::Float,
                kind: Op::Call {
                    callee_name: name.into(),
                    args: vec![1],
                    flags: 0,
                },
            };
            validate_kernel(&kernel, Device::default()).unwrap();
        }
    }
}
