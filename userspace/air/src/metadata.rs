// SPDX-License-Identifier: BSD-3-Clause
// Rust port of lzhoang2801/NVDriver, src/userspace/nvair2nir/src/air_metadata.cpp.
//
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

//! AIR reflection without instruction lowering. LLVM record numbering is
//! normalized once by parser.rs (tuple operands are nullable, zero-based IDs).
//! The tag schemas follow air_metadata.cpp and docs/METAL-3D-DESIGN.md §1.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use crate::bitstream::{err, parse_bitstream, Result};
use crate::ir::{AirAccess, AirArg, AirArgKind, AirConstant, AirKernel, AirType, AirValue};
use crate::parser::{parse_module_records, FuncDecl, MdNode, ModuleRecords};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Unknown,
    Compute,
    Vertex,
    Fragment,
    Mesh,
    Object,
}

impl Stage {
    /// Stage numbers used by AirKernel differ from MTLB TYPE bytes.
    pub fn ir_stage(self) -> Option<u32> {
        match self {
            Self::Compute => Some(0),
            Self::Vertex => Some(1),
            Self::Fragment => Some(2),
            Self::Mesh => Some(3),
            Self::Object => Some(4),
            Self::Unknown => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ArgSemantic {
    #[default]
    Unknown,
    Buffer,
    IndirectBuffer,
    Texture,
    Sampler,
    Threadgroup,
    ObjectPayload,
    MeshGridProperties,
    Mesh,
    StageInput,
    Position,
    VertexId,
    InstanceId,
    BaseVertex,
    BaseInstance,
    ThreadPositionInGrid,
    ThreadPositionInThreadgroup,
    ThreadgroupPositionInGrid,
    ThreadIndexInThreadgroup,
    ThreadIndexInSimdgroup,
    SimdgroupIndexInThreadgroup,
    ThreadsPerGrid,
    ThreadgroupsPerGrid,
    ThreadsPerThreadgroup,
    DispatchThreadsPerThreadgroup,
    ThreadsPerSimdgroup,
    SimdgroupsPerThreadgroup,
    ThreadIndexInQuadgroup,
    QuadgroupIndexInThreadgroup,
    QuadgroupsPerThreadgroup,
    ThreadsPerQuadgroup,
    FrontFacing,
    SampleId,
    SampleMask,
    PrimitiveId,
    PointCoord,
    BarycentricCoord,
    Layer,
    ViewportIndex,
}

impl ArgSemantic {
    fn ir_kind(self) -> AirArgKind {
        match self {
            Self::Buffer | Self::Threadgroup => AirArgKind::Buffer,
            Self::Texture => AirArgKind::Texture,
            Self::Sampler => AirArgKind::Sampler,
            Self::VertexId => AirArgKind::VertexId,
            Self::InstanceId => AirArgKind::InstanceId,
            Self::Position => AirArgKind::FragmentPosition,
            Self::ThreadPositionInGrid => AirArgKind::ThreadPositionInGrid,
            Self::ThreadPositionInThreadgroup => AirArgKind::ThreadPositionInThreadgroup,
            Self::ThreadgroupPositionInGrid => AirArgKind::ThreadgroupPositionInGrid,
            Self::ThreadIndexInThreadgroup => AirArgKind::ThreadIndexInThreadgroup,
            Self::ThreadsPerThreadgroup => AirArgKind::ThreadsPerThreadgroup,
            Self::ThreadIndexInSimdgroup => AirArgKind::ThreadIndexInSimdgroup,
            Self::SimdgroupsPerThreadgroup => AirArgKind::SimdgroupsPerThreadgroup,
            Self::SimdgroupIndexInThreadgroup => AirArgKind::SimdgroupIndexInThreadgroup,
            Self::ThreadsPerSimdgroup => AirArgKind::ThreadsPerSimdgroup,
            Self::ThreadIndexInQuadgroup => AirArgKind::ThreadIndexInQuadgroup,
            Self::QuadgroupsPerThreadgroup => AirArgKind::QuadgroupsPerThreadgroup,
            Self::QuadgroupIndexInThreadgroup => AirArgKind::QuadgroupIndexInThreadgroup,
            Self::ThreadsPerQuadgroup => AirArgKind::ThreadsPerQuadgroup,
            Self::ObjectPayload => AirArgKind::ObjectPayload,
            Self::MeshGridProperties => AirArgKind::MeshGridProperties,
            Self::Mesh => AirArgKind::Mesh,
            _ => AirArgKind::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Interpolation {
    #[default]
    Smooth,
    Flat,
    NoPerspective,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InterpolationLocation {
    #[default]
    Center,
    Centroid,
    Sample,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlBuffer {
    DefaultUniform,
    Uniform,
    TransformFeedback,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Varying {
    /// Preserve the complete generated(...) or user(...) key for stage linking.
    pub attribute: String,
    pub location: Option<u32>,
    pub explicit: bool,
}

#[derive(Debug, Clone)]
pub struct AirArgDesc {
    /// The compatible IR view. Sampled textures use Read, threadgroup memory
    /// uses Buffer with address space 3. See semantic and sampled for details.
    pub arg: AirArg,
    pub semantic: ArgSemantic,
    pub buffer_size: u32,
    pub array_size: u32,
    /// Numeric resource binding before any GL slot remapping.
    pub binding: Option<u32>,
    pub location_global: Option<u32>,
    pub varying: Varying,
    pub interpolation: Interpolation,
    pub interpolation_location: InterpolationLocation,
    pub interpolation_function: bool,
    pub sampled: bool,
    pub unused: bool,
    pub gl_binding: Option<u32>,
    pub gl_buffer: Option<GlBuffer>,
    struct_info: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputSemantic {
    #[default]
    Unknown,
    Position,
    PointSize,
    RenderTarget,
    Depth,
    SampleMask,
    ClipDistance,
    CullDistance,
    Layer,
    ViewportIndex,
    CullPrimitive,
    UserOutput,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DepthQualifier {
    #[default]
    Any,
    Greater,
    Less,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AirOutDesc {
    pub field_index: u32,
    pub semantic: OutputSemantic,
    pub index: u32,
    pub blend_index: u32,
    pub varying: Varying,
    pub array_size: Option<u32>,
    pub depth_qualifier: DepthQualifier,
    pub name: String,
    pub type_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MeshTopology {
    Point,
    Line,
    #[default]
    Triangle,
}

#[derive(Debug, Clone, Default)]
pub struct MeshInfo {
    pub vertices: Vec<AirOutDesc>,
    pub primitives: Vec<AirOutDesc>,
    pub max_vertices: u32,
    pub max_primitives: u32,
    pub topology: MeshTopology,
}

#[derive(Debug, Clone)]
pub struct AirEntryPoint {
    pub stage: Stage,
    pub name: String,
    pub func_value_id: u32,
    pub args: Vec<AirArgDesc>,
    pub outputs: Vec<AirOutDesc>,
    /// Required dimensions only. A thread count limit does not fix the shape.
    pub workgroup_size: Option<[u32; 3]>,
    pub max_total_threads_per_threadgroup: Option<u32>,
    pub early_fragment_tests: bool,
    pub mesh: MeshInfo,
}

impl AirEntryPoint {
    fn new(stage: Stage, function: &FuncDecl) -> Self {
        Self {
            stage,
            name: function.name.clone(),
            func_value_id: function.value_id,
            args: Vec::new(),
            outputs: Vec::new(),
            workgroup_size: None,
            max_total_threads_per_threadgroup: None,
            early_fragment_tests: false,
            mesh: MeshInfo::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionConstant {
    pub global_value_id: u32,
    pub index: u32,
    pub name: Option<String>,
    pub type_name: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AirMetadata {
    pub air_version: [u32; 3],
    pub language: Option<String>,
    pub language_version: [u32; 3],
    pub entries: Vec<AirEntryPoint>,
    pub function_constants: Vec<FunctionConstant>,
}

impl AirMetadata {
    /// Match by LLVM value identity, including for unnamed functions.
    pub fn for_kernel(&self, kernel: &AirKernel) -> Option<&AirEntryPoint> {
        self.entries.iter().find(|ep| {
            ep.func_value_id == kernel.func_value_id && ep.stage.ir_stage() == Some(kernel.stage)
        })
    }
}

/// Reflect wrapped or raw bitcode, including functions with instructions that
/// the IR decoder cannot yet lower.
pub fn parse_air_metadata(data: &[u8]) -> Result<AirMetadata> {
    let blocks = parse_bitstream(data)?;
    let records = parse_module_records(&blocks)?;
    Table::from_records(&records).decode()
}

type Id = Option<usize>;
type Tuple = [Id];

struct Table<'a> {
    nodes: &'a [MdNode],
    named: &'a HashMap<String, Vec<usize>>,
    values: &'a [AirValue],
    functions: &'a [FuncDecl],
}

impl<'a> Table<'a> {
    fn from_records(records: &'a ModuleRecords<'_>) -> Self {
        Self {
            nodes: &records.md_nodes,
            named: &records.named_md,
            values: &records.module_values,
            functions: &records.func_decls,
        }
    }

    fn tuple(&self, id: Id) -> Option<&'a Tuple> {
        match self.nodes.get(id?)? {
            MdNode::Tuple(t) => Some(t),
            _ => None,
        }
    }

    fn string(&self, id: Id) -> Option<&'a str> {
        match self.nodes.get(id?)? {
            MdNode::String(s) => Some(s),
            _ => None,
        }
    }

    fn value_id(&self, id: Id) -> Option<u32> {
        match self.nodes.get(id?)? {
            MdNode::Value { val_id, .. } if (*val_id as usize) < self.values.len() => Some(*val_id),
            _ => None,
        }
    }

    fn integer(&self, id: Id) -> Option<u32> {
        match self.values[self.value_id(id)? as usize].constant.as_ref()? {
            AirConstant::Int(i) => u32::try_from(*i).ok(),
            AirConstant::Null => Some(0),
            _ => None,
        }
    }

    fn named_tuples(&self, key: &str) -> impl Iterator<Item = &'a Tuple> + '_ {
        self.named
            .get(key)
            .into_iter()
            .flatten()
            .filter_map(|&id| self.tuple(Some(id)))
    }

    fn version(&self, key: &str) -> (Option<String>, [u32; 3]) {
        let mut version = [2, 4, 0];
        let mut cursor = self.cursor(self.named_tuples(key).next().unwrap_or_default());
        let language = cursor.string().map(str::to_owned);
        for component in &mut version {
            if let Some(n) = self.integer(cursor.next()) {
                *component = n;
            }
        }
        (language, version)
    }

    fn decode(&self) -> Result<AirMetadata> {
        let (_, air_version) = self.version("air.version");
        let (language, language_version) = self.version("air.language_version");
        let gl = language.as_deref().is_some_and(|s| s.starts_with("OpenGL"));
        let mut entries = Vec::new();
        for (key, stage) in [
            ("air.vertex", Stage::Vertex),
            ("air.fragment", Stage::Fragment),
            ("air.kernel", Stage::Compute),
            ("air.mesh", Stage::Mesh),
            ("air.object", Stage::Object),
        ] {
            for tuple in self.named_tuples(key) {
                let Some(id) = self.value_id(at(tuple, 0)) else {
                    continue;
                };
                let Some(function) = self.functions.iter().find(|f| f.value_id == id) else {
                    continue;
                };
                let mut ep = AirEntryPoint::new(stage, function);
                ep.outputs = self.outputs(at(tuple, 1));
                assign_locations(
                    ep.outputs
                        .iter_mut()
                        .filter(|o| o.semantic == OutputSemantic::UserOutput)
                        .map(|o| &mut o.varying),
                );
                let args = self.tuple(at(tuple, 2)).unwrap_or_default();
                for (index, &arg_id) in args.iter().enumerate() {
                    if let Some(t) = self.tuple(arg_id) {
                        ep.args
                            .push(self.argument(t, index as u32, function, &mut ep.mesh)?);
                    }
                }
                assign_locations(
                    ep.args
                        .iter_mut()
                        .filter(|a| a.semantic == ArgSemantic::StageInput)
                        .map(|a| &mut a.varying),
                );
                assign_gl_bindings(&mut ep, gl)?;
                for &extra in tuple.iter().skip(3) {
                    if let Some(t) = self.tuple(extra) {
                        self.attribute(t, &mut ep);
                    }
                }
                entries.push(ep);
            }
        }
        if entries.is_empty() {
            entries.extend(
                self.functions
                    .iter()
                    .filter(|f| !f.is_proto)
                    .map(|f| AirEntryPoint::new(Stage::Compute, f)),
            );
        }
        if entries.is_empty() {
            return Err(err("no shader entry points found in AIR bitcode"));
        }
        let function_constants = self
            .named_tuples("air.function_constants")
            .filter_map(|t| {
                let global_value_id = self.value_id(at(t, 0))?;
                let (index, name, type_name) = if let Some(index) = self.integer(at(t, 3)) {
                    (
                        index,
                        self.string(at(t, 2)).map(str::to_owned),
                        self.string(at(t, 1)).map(str::to_owned),
                    )
                } else {
                    (self.integer(at(t, 1))?, None, None)
                };
                Some(FunctionConstant {
                    global_value_id,
                    index,
                    name,
                    type_name,
                })
            })
            .collect();
        Ok(AirMetadata {
            air_version,
            language,
            language_version,
            entries,
            function_constants,
        })
    }

    fn attribute(&self, t: &Tuple, ep: &mut AirEntryPoint) {
        let mut c = self.cursor(t);
        match c.string() {
            Some("air.max_total_threads_per_threadgroup") => {
                if let Some(n @ 1..=1024) = c.integer() {
                    ep.max_total_threads_per_threadgroup = Some(n);
                }
            }
            Some("air.threads_per_threadgroup" | "reqd_work_group_size") => {
                if let (Some(x), Some(y), Some(z)) = (c.integer(), c.integer(), c.integer()) {
                    ep.workgroup_size = Some([x.max(1), y.max(1), z.max(1)]);
                }
            }
            Some("air.early_fragment_tests") => ep.early_fragment_tests = true,
            Some("air.max_vertex_count") => {
                ep.mesh.max_vertices = c.integer().unwrap_or(ep.mesh.max_vertices)
            }
            Some("air.max_primitive_count") => {
                ep.mesh.max_primitives = c.integer().unwrap_or(ep.mesh.max_primitives)
            }
            _ => {}
        }
    }

    fn cursor<'b>(&'b self, tuple: &'b Tuple) -> Cursor<'b> {
        Cursor {
            table: self,
            rest: tuple,
        }
    }
}

fn at(t: &Tuple, i: usize) -> Id {
    t.get(i).copied().flatten()
}

// Optional parameters consume only the expected node kind. This keeps a
// missing parameter from swallowing the next tag.
struct Cursor<'a> {
    table: &'a Table<'a>,
    rest: &'a Tuple,
}

impl<'a> Cursor<'a> {
    fn next(&mut self) -> Id {
        let (&id, tail) = self.rest.split_first()?;
        self.rest = tail;
        id
    }

    fn tag(&mut self) -> Option<&'a str> {
        while !self.rest.is_empty() {
            let id = self.next();
            if let Some(s) = self.table.string(id) {
                return Some(s);
            }
        }
        None
    }

    fn string(&mut self) -> Option<&'a str> {
        let value = self.table.string(at(self.rest, 0))?;
        self.next();
        Some(value)
    }

    fn integer(&mut self) -> Option<u32> {
        let n = self.table.integer(at(self.rest, 0))?;
        self.next();
        Some(n)
    }

    fn varying(&mut self, varying: &mut Varying) {
        if let Some(location) = self.integer() {
            varying.location = Some(location);
            varying.explicit = true;
        } else if let Some(name) = self
            .table
            .string(at(self.rest, 0))
            .filter(|s| !s.starts_with("air."))
        {
            varying.attribute = name.to_owned();
            self.next();
        }
    }
}

fn assign_locations<'a>(varyings: impl Iterator<Item = &'a mut Varying>) {
    let mut occupied = HashSet::new();
    let mut implicit = Vec::new();
    for varying in varyings {
        if let Some(location) = varying.location {
            occupied.insert(location);
        } else if !varying.attribute.is_empty() {
            implicit.push(varying);
        }
    }
    let available = (0..=u32::MAX).filter(|n| !occupied.contains(n));
    for (v, n) in implicit.into_iter().zip(available) {
        v.location = Some(n);
    }
}

impl Table<'_> {
    fn argument(
        &self,
        tuple: &Tuple,
        ordinal: u32,
        function: &FuncDecl,
        mesh: &mut MeshInfo,
    ) -> Result<AirArgDesc> {
        use ArgSemantic::*;
        let mut c = self.cursor(tuple);
        let arg_index = c.integer().unwrap_or(ordinal);
        let ty = match &function.func_ty {
            AirType::Function { params, .. } => params
                .get(arg_index as usize)
                .cloned()
                .unwrap_or(AirType::Opaque),
            _ => AirType::Opaque,
        };
        let value_id = u32::try_from(self.values.len())
            .ok()
            .and_then(|base| base.checked_add(arg_index))
            .ok_or_else(|| err("AIR argument value ID overflow"))?;
        let mut d = AirArgDesc {
            arg: AirArg {
                arg_index,
                value_id,
                kind: AirArgKind::Unknown,
                buffer_index: 0,
                address_space: 0,
                access: AirAccess::Read,
                type_size: 0,
                type_align: 0,
                ty,
                name: String::new(),
                type_name: String::new(),
            },
            semantic: Unknown,
            buffer_size: 0,
            array_size: 1,
            binding: None,
            location_global: None,
            varying: Varying::default(),
            interpolation: Interpolation::Smooth,
            interpolation_location: InterpolationLocation::Center,
            interpolation_function: false,
            sampled: false,
            unused: false,
            gl_binding: None,
            gl_buffer: None,
            struct_info: None,
        };
        let mut location = None;
        while let Some(tag) = c.tag() {
            match tag {
                "air.buffer" | "air.visible_function_table" => d.semantic = Buffer,
                "air.default_uniform" | "air.uniform" | "air.vertex_transform_feedback" => {
                    d.semantic = Buffer;
                    d.arg.address_space = 2;
                    d.gl_buffer = Some(match tag {
                        "air.default_uniform" => GlBuffer::DefaultUniform,
                        "air.uniform" => GlBuffer::Uniform,
                        _ => {
                            d.arg.address_space = 1;
                            d.gl_binding = c.integer();
                            GlBuffer::TransformFeedback
                        }
                    });
                }
                "air.indirect_buffer" => d.semantic = IndirectBuffer,
                "air.texture" => d.semantic = Texture,
                "air.sampler" => d.semantic = Sampler,
                "air.threadgroup" => d.semantic = Threadgroup,
                "air.payload" => d.semantic = ObjectPayload,
                "air.mesh_grid_properties" => d.semantic = MeshGridProperties,
                "air.mesh" => {
                    d.semantic = Mesh;
                    if let Some(info) = self.tuple(at(c.rest, 0)) {
                        self.mesh_info(info, mesh);
                        c.next();
                    }
                }
                "air.vertex_input" | "air.fragment_input" => {
                    d.semantic = StageInput;
                    c.varying(&mut d.varying);
                }
                "air.position" => d.semantic = Position,
                "air.vertex_id" => d.semantic = VertexId,
                "air.instance_id" => d.semantic = InstanceId,
                "air.base_vertex" => d.semantic = BaseVertex,
                "air.base_instance" => d.semantic = BaseInstance,
                "air.thread_position_in_grid" => d.semantic = ThreadPositionInGrid,
                "air.thread_position_in_threadgroup" => d.semantic = ThreadPositionInThreadgroup,
                "air.threadgroup_position_in_grid" => d.semantic = ThreadgroupPositionInGrid,
                "air.thread_index_in_threadgroup" => d.semantic = ThreadIndexInThreadgroup,
                "air.thread_index_in_simdgroup" => d.semantic = ThreadIndexInSimdgroup,
                "air.simdgroup_index_in_threadgroup" => d.semantic = SimdgroupIndexInThreadgroup,
                "air.threads_per_grid" => d.semantic = ThreadsPerGrid,
                "air.threadgroups_per_grid" => d.semantic = ThreadgroupsPerGrid,
                "air.threads_per_threadgroup" => d.semantic = ThreadsPerThreadgroup,
                "air.dispatch_threads_per_threadgroup" => {
                    d.semantic = DispatchThreadsPerThreadgroup
                }
                "air.threads_per_simdgroup" => d.semantic = ThreadsPerSimdgroup,
                "air.simdgroups_per_threadgroup" => d.semantic = SimdgroupsPerThreadgroup,
                "air.thread_index_in_quadgroup" => d.semantic = ThreadIndexInQuadgroup,
                "air.quadgroup_index_in_threadgroup" => d.semantic = QuadgroupIndexInThreadgroup,
                "air.quadgroups_per_threadgroup" => d.semantic = QuadgroupsPerThreadgroup,
                "air.threads_per_quadgroup" => d.semantic = ThreadsPerQuadgroup,
                "air.front_facing" => d.semantic = FrontFacing,
                "air.sample_id" => d.semantic = SampleId,
                "air.sample_mask" | "air.sample_mask_in" => d.semantic = SampleMask,
                "air.primitive_id" => d.semantic = PrimitiveId,
                "air.point_coord" => d.semantic = PointCoord,
                "air.barycentric_coord" => d.semantic = BarycentricCoord,
                "air.render_target_array_index" => d.semantic = Layer,
                "air.viewport_array_index" => d.semantic = ViewportIndex,
                "air.buffer_size" => d.buffer_size = c.integer().unwrap_or(d.buffer_size),
                "air.binding" => d.gl_binding = c.integer(),
                "air.location" => location = c.integer(),
                "air.location_index" => {
                    location = c.integer();
                    if location.is_none() {
                        if let Some(id) = self.value_id(at(c.rest, 0)) {
                            d.location_global = Some(id);
                            c.next();
                        }
                    }
                    d.array_size = c.integer().unwrap_or(1).max(1);
                }
                "air.address_space" => {
                    d.arg.address_space = c.integer().unwrap_or(d.arg.address_space)
                }
                "air.read" => d.arg.access = AirAccess::Read,
                "air.write" => d.arg.access = AirAccess::Write,
                "air.read_write" => d.arg.access = AirAccess::ReadWrite,
                "air.sample" if d.semantic == StageInput => {
                    d.interpolation_location = InterpolationLocation::Sample
                }
                "air.sample" => d.sampled = true,
                "air.center" => d.interpolation_location = InterpolationLocation::Center,
                "air.centroid" => d.interpolation_location = InterpolationLocation::Centroid,
                "air.interpolation_function" => d.interpolation_function = true,
                "air.flat" => d.interpolation = Interpolation::Flat,
                "air.no_perspective" => d.interpolation = Interpolation::NoPerspective,
                "air.perspective" => d.interpolation = Interpolation::Smooth,
                "air.arg_type_size" => d.arg.type_size = c.integer().unwrap_or(d.arg.type_size),
                "air.arg_type_align_size" => {
                    d.arg.type_align = c.integer().unwrap_or(d.arg.type_align)
                }
                "air.arg_type_name" => d.arg.type_name = c.string().unwrap_or_default().to_owned(),
                "air.arg_name" => d.arg.name = c.string().unwrap_or_default().to_owned(),
                "air.arg_unused" => d.unused = true,
                "air.struct_type_info" => d.struct_info = c.next(),
                _ => {}
            }
        }
        if d.semantic == StageInput && location.is_some() {
            d.varying.location = location;
            d.varying.explicit = true;
        }
        d.binding = location.or(d.gl_binding);
        d.arg.buffer_index = d.binding.unwrap_or_default();
        if d.arg.address_space == 0 {
            if let AirType::Pointer { addr_space, .. } = d.arg.ty {
                d.arg.address_space = addr_space;
            }
        }
        match (d.semantic, d.arg.address_space) {
            (Buffer, 3) => d.semantic = Threadgroup,
            (Buffer, 0) => d.arg.address_space = 1,
            (Threadgroup, 0) => d.arg.address_space = 3,
            _ => {}
        }
        d.arg.kind = d.semantic.ir_kind();
        Ok(d)
    }

    fn outputs(&self, id: Id) -> Vec<AirOutDesc> {
        self.tuple(id)
            .unwrap_or_default()
            .iter()
            .enumerate()
            .filter_map(|(i, &id)| {
                let mut c = self.cursor(self.tuple(id)?);
                let mut o = AirOutDesc {
                    field_index: i as u32,
                    ..Default::default()
                };
                use OutputSemantic::*;
                while let Some(tag) = c.tag() {
                    match tag {
                        "air.position" => o.semantic = Position,
                        "air.point_size" => o.semantic = PointSize,
                        "air.render_target" => {
                            o.semantic = RenderTarget;
                            o.index = c.integer().unwrap_or(0);
                            o.blend_index = c.integer().unwrap_or(0);
                        }
                        "air.dual_source_blending" => o.blend_index = c.integer().unwrap_or(1),
                        "air.depth" => o.semantic = Depth,
                        "air.depth_qualifier" => {
                            o.depth_qualifier = match c.string() {
                                Some("air.greater") => DepthQualifier::Greater,
                                Some("air.less") => DepthQualifier::Less,
                                _ => DepthQualifier::Any,
                            }
                        }
                        "air.sample_mask" => o.semantic = SampleMask,
                        "air.clip_distance"
                        | "air.cull_distance"
                        | "air.clip_distance_array_size"
                        | "air.cull_distance_array_size" => {
                            if tag == "air.clip_distance" {
                                o.semantic = ClipDistance;
                            }
                            if tag == "air.cull_distance" {
                                o.semantic = CullDistance;
                            }
                            if let Some(n @ 1..) = c.integer() {
                                o.array_size = Some(n);
                            }
                        }
                        "air.render_target_array_index" => o.semantic = Layer,
                        "air.viewport_array_index" => o.semantic = ViewportIndex,
                        "air.cull_primitive" => o.semantic = CullPrimitive,
                        "air.location" | "air.location_index" => c.varying(&mut o.varying),
                        "air.vertex_output"
                        | "air.mesh_vertex_data"
                        | "air.mesh_primitive_data" => {
                            o.semantic = UserOutput;
                            if tag != "air.vertex_output" {
                                o.index = c.integer().unwrap_or_default();
                            }
                            c.varying(&mut o.varying);
                        }
                        "air.arg_type_name" => {
                            o.type_name = c.string().unwrap_or_default().to_owned()
                        }
                        "air.arg_name" => o.name = c.string().unwrap_or_default().to_owned(),
                        _ => {}
                    }
                }
                Some(o)
            })
            .collect()
    }

    fn mesh_info(&self, t: &Tuple, m: &mut MeshInfo) {
        if t.len() < 6 || self.string(t[0]) != Some("air.mesh_type_info") {
            return;
        }
        m.vertices = self.outputs(t[1]);
        m.primitives = self.outputs(t[2]);
        let user_outputs = m
            .vertices
            .iter_mut()
            .chain(&mut m.primitives)
            .filter(|o| o.semantic == OutputSemantic::UserOutput);
        for (i, o) in user_outputs.enumerate() {
            o.varying.location = Some(i as u32);
        }
        m.max_vertices = self.integer(t[3]).unwrap_or_default();
        m.max_primitives = self.integer(t[4]).unwrap_or_default();
        m.topology = match self.string(t[5]) {
            Some("air.point") => MeshTopology::Point,
            Some("air.line") => MeshTopology::Line,
            _ => MeshTopology::Triangle,
        };
    }
}

// air_metadata.cpp parse_stage_entries and nvair2nir.h NV_ROOT_CBUF_MAX_BUFFERS.
// Vertex buffers 2..17 are reserved for streams in GL-AIR.
fn assign_gl_bindings(ep: &mut AirEntryPoint, gl_language: bool) -> Result<()> {
    let tagged = ep
        .args
        .iter()
        .any(|a| a.gl_binding.is_some() || a.gl_buffer.is_some());
    if !tagged && !gl_language {
        return Ok(());
    }
    let (prefix, base) = match ep.stage {
        Stage::Vertex => ("vs_", 18),
        Stage::Fragment => ("fs_", 2),
        _ => ("", 2),
    };
    let mut used: HashSet<u32> = ep
        .args
        .iter()
        .filter(|a| a.semantic == ArgSemantic::Buffer && a.gl_buffer.is_none())
        .map(|a| a.arg.buffer_index)
        .collect();
    if ep.stage == Stage::Vertex {
        used.extend(2..18);
    }
    let mut next_tf = 0;
    for d in &mut ep.args {
        if !tagged && !d.arg.name.is_empty() {
            continue;
        }
        let index = d.arg.buffer_index;
        let unit = d.gl_binding.unwrap_or(index);
        if let Some(kind) = d.gl_buffer {
            let preferred = if kind == GlBuffer::DefaultUniform {
                0
            } else {
                base
            };
            d.arg.buffer_index = std::iter::once(preferred)
                .chain(base..31)
                .chain([1])
                .find(|&slot| used.insert(slot))
                .ok_or_else(|| err("GL-AIR buffer slots exhausted"))?;
            d.arg.name = match kind {
                GlBuffer::DefaultUniform => format!("{prefix}uniform_buffer"),
                GlBuffer::Uniform => format!("{prefix}ubo_{}", d.gl_binding.unwrap_or_default()),
                GlBuffer::TransformFeedback => {
                    let index = d.gl_binding.unwrap_or(next_tf);
                    next_tf = next_tf.max(index.saturating_add(1));
                    format!("tf_buffer_{index}")
                }
            };
        } else {
            match d.semantic {
                ArgSemantic::Texture => d.arg.name = format!("{prefix}tex_{unit}"),
                ArgSemantic::Sampler => d.arg.name = format!("{prefix}smp_{unit}"),
                ArgSemantic::Buffer if gl_language && d.arg.name.is_empty() => {
                    if index == 0 {
                        d.arg.name = format!("{prefix}uniform_buffer");
                    } else if !prefix.is_empty() && index >= base {
                        d.arg.name = format!("{prefix}ubo_{}", index - base);
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SlotKind {
    #[default]
    Constant,
    Buffer,
    IndirectBuffer,
    Texture,
    Sampler,
    IndirectCommandBuffer,
    RenderPipeline,
    ComputePipeline,
    VisibleFunctionTable,
    IntersectionFunctionTable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArgumentSlot {
    pub arg_index: u32,
    pub byte_offset: u32,
    pub byte_size: u32,
    pub kind: SlotKind,
    /// Array elements share the same nested layout.
    pub nested: Option<std::sync::Arc<ArgumentBufferLayout>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArgumentBufferLayout {
    pub encoded_length: u32,
    pub alignment: u32,
    pub slots: Vec<ArgumentSlot>,
}

/// Reflect one buffer on demand. Inline struct arrays are flattened into the
/// enclosing layout. An indirect buffer keeps its own coordinate system.
pub fn reflect_air_arg_buffer(
    data: &[u8],
    entry: Option<&str>,
    buffer_index: u32,
) -> Result<ArgumentBufferLayout> {
    let blocks = parse_bitstream(data)?;
    let records = parse_module_records(&blocks)?;
    let table = Table::from_records(&records);
    let metadata = table.decode()?;
    let arg = metadata
        .entries
        .iter()
        .filter(|ep| entry.is_none_or(|name| name.is_empty() || ep.name == name))
        .flat_map(|ep| &ep.args)
        .find(|d| {
            matches!(
                d.semantic,
                ArgSemantic::Buffer | ArgSemantic::IndirectBuffer
            ) && d.binding == Some(buffer_index)
        })
        .ok_or_else(|| err("AIR argument buffer not found"))?;
    LayoutReader::new(&table).read(
        arg.struct_info,
        arg.buffer_size.max(arg.arg.type_size),
        arg.arg.type_align,
        0,
    )
}

// air_metadata.cpp parse_struct_info_into, build_layout_from_struct_info.
// Bound the work of expanding arrays and repeated references independently
// of the size of a declared buffer. This is a decoder limit, not a GPU limit.
struct LayoutReader<'a> {
    table: &'a Table<'a>,
    remaining: usize,
}

fn layout_overflow() -> crate::bitstream::ParseError {
    err("AIR argument buffer layout overflow")
}

fn advance(base: u32, count: u32, stride: u32) -> Result<u32> {
    count
        .checked_mul(stride)
        .and_then(|n| base.checked_add(n))
        .ok_or_else(layout_overflow)
}

impl<'a> LayoutReader<'a> {
    fn new(table: &'a Table<'a>) -> Self {
        Self {
            table,
            remaining: 1 << 20,
        }
    }

    fn charge(&mut self, count: usize) -> Result<()> {
        self.remaining = self
            .remaining
            .checked_sub(count)
            .ok_or_else(|| err("AIR argument buffer expansion limit exceeded"))?;
        Ok(())
    }

    fn read(
        &mut self,
        id: Id,
        declared_size: u32,
        align: u32,
        depth: u32,
    ) -> Result<ArgumentBufferLayout> {
        let alignment = align.max(8);
        if !alignment.is_power_of_two() {
            return Err(err("invalid AIR argument buffer alignment"));
        }
        let (slots, end) = self.fields(id, depth)?;
        let encoded_length = declared_size
            .max(end)
            .max(1)
            .checked_next_multiple_of(alignment)
            .ok_or_else(layout_overflow)?;
        Ok(ArgumentBufferLayout {
            encoded_length,
            alignment,
            slots,
        })
    }

    fn fields(&mut self, id: Id, depth: u32) -> Result<(Vec<ArgumentSlot>, u32)> {
        if depth > 16 {
            return Err(err("AIR argument buffer nesting exceeds 16"));
        }
        let table = self.table;
        let tuple = table
            .tuple(id)
            .ok_or_else(|| err("missing AIR struct type information"))?;
        self.charge(tuple.len())?;
        let mut c = table.cursor(tuple);
        let mut slots = Vec::new();
        let mut end = 0;
        while !c.rest.is_empty() {
            let sub = if table.string(at(c.rest, 0)) == Some("air.struct_type_info") {
                c.next();
                c.next()
            } else {
                None
            };
            // Each field gives byte offset, element size, array length, type, name.
            let [off, size, len, _, _, rest @ ..] = c.rest else {
                break;
            };
            let (Some(offset), Some(size), Some(len)) = (
                table.integer(*off),
                table.integer(*size),
                table.integer(*len),
            ) else {
                c.next();
                continue;
            };
            c.rest = rest;
            let size = if size == 0 { 8 } else { size };
            end = end.max(advance(offset, len.max(1), size)?);
            if table.string(at(c.rest, 0)) != Some("air.indirect_argument") {
                continue;
            }
            c.next();
            let indirect = c.next();
            if sub.is_some() {
                let base = table.integer(indirect).unwrap_or_default();
                let (fields, sub_end) = self.fields(sub, depth + 1)?;
                end = end.max(
                    advance(offset, len.saturating_sub(1), size)?
                        .checked_add(sub_end)
                        .ok_or_else(layout_overflow)?,
                );
                if fields.is_empty() {
                    continue;
                }
                let stride = u32::try_from(fields.len()).map_err(|_| layout_overflow())?;
                self.charge(len.max(1).checked_mul(stride).ok_or_else(layout_overflow)? as usize)?;
                for i in 0..len.max(1) {
                    for field in &fields {
                        slots.push(ArgumentSlot {
                            arg_index: advance(base, i, stride)?
                                .checked_add(field.arg_index)
                                .ok_or_else(layout_overflow)?,
                            byte_offset: advance(offset, i, size)?
                                .checked_add(field.byte_offset)
                                .ok_or_else(layout_overflow)?,
                            ..field.clone()
                        });
                    }
                }
            } else if let Some(leaf) = table.tuple(indirect) {
                let (slot, count) = self.leaf(leaf, offset, size, len, depth)?;
                end = end.max(advance(offset, count, size)?);
                self.charge(count as usize)?;
                for i in 0..count {
                    slots.push(ArgumentSlot {
                        arg_index: slot.arg_index.checked_add(i).ok_or_else(layout_overflow)?,
                        byte_offset: advance(offset, i, size)?,
                        ..slot.clone()
                    });
                }
            }
        }
        Ok((slots, end))
    }

    fn leaf(
        &mut self,
        t: &Tuple,
        byte_offset: u32,
        byte_size: u32,
        len: u32,
        depth: u32,
    ) -> Result<(ArgumentSlot, u32)> {
        self.charge(t.len())?;
        let mut c = self.table.cursor(t);
        let mut kind = SlotKind::Constant;
        let (mut arg_index, mut count) = (0, 1);
        let (mut info, mut size, mut align) = (None, 0, 8);
        while let Some(tag) = c.tag() {
            match tag {
                "air.indirect_constant" => kind = SlotKind::Constant,
                "air.buffer" => kind = SlotKind::Buffer,
                "air.indirect_buffer" => kind = SlotKind::IndirectBuffer,
                "air.texture" => kind = SlotKind::Texture,
                "air.sampler" => kind = SlotKind::Sampler,
                "air.indirect_command_buffer" | "air.command_buffer" => {
                    kind = SlotKind::IndirectCommandBuffer
                }
                "air.render_pipeline" | "air.render_pipeline_state" => {
                    kind = SlotKind::RenderPipeline
                }
                "air.compute_pipeline" | "air.compute_pipeline_state" => {
                    kind = SlotKind::ComputePipeline
                }
                "air.visible_function_table" => kind = SlotKind::VisibleFunctionTable,
                "air.intersection_function_table" => kind = SlotKind::IntersectionFunctionTable,
                "air.location_index" => {
                    arg_index = c.integer().unwrap_or(0);
                    count = c.integer().unwrap_or(1).max(1);
                }
                "air.struct_type_info" => info = c.next(),
                "air.arg_type_size" => size = c.integer().unwrap_or_default(),
                "air.arg_type_align_size" => align = c.integer().unwrap_or(8),
                _ => {}
            }
        }
        let nested = if info.is_some() {
            Some(std::sync::Arc::new(self.read(
                info,
                size,
                align,
                depth + 1,
            )?))
        } else {
            None
        };
        Ok((
            ArgumentSlot {
                arg_index,
                byte_offset,
                byte_size,
                kind,
                nested,
            },
            if len > 0 { len } else { count },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_numbers_are_stable() {
        assert_eq!(Stage::Compute.ir_stage(), Some(0));
        assert_eq!(Stage::Vertex.ir_stage(), Some(1));
        assert_eq!(Stage::Fragment.ir_stage(), Some(2));
        assert_eq!(Stage::Mesh.ir_stage(), Some(3));
        assert_eq!(Stage::Object.ir_stage(), Some(4));
        assert_eq!(Stage::Unknown.ir_stage(), None);
    }

    // Build the same zero-based node graph as parser.rs without requiring a
    // local Metal compiler. The first node represents the function value.
    struct Fixture {
        nodes: Vec<MdNode>,
        values: Vec<AirValue>,
        named: HashMap<String, Vec<usize>>,
        function: FuncDecl,
    }

    impl Fixture {
        fn new() -> Self {
            let ty = AirType::Function {
                ret: Box::new(AirType::Void),
                params: vec![AirType::Pointer {
                    pointee: Box::new(AirType::Int(32)),
                    addr_space: 3,
                }],
                vararg: false,
            };
            Self {
                nodes: vec![MdNode::Value {
                    _ty_id: 0,
                    val_id: 0,
                }],
                values: vec![AirValue::ssa(ty.clone())],
                named: HashMap::new(),
                function: FuncDecl {
                    name: "main".into(),
                    value_id: 0,
                    func_ty: ty,
                    is_proto: false,
                },
            }
        }

        fn node(&mut self, node: MdNode) -> Id {
            self.nodes.push(node);
            Some(self.nodes.len() - 1)
        }

        fn tuple(&mut self, ids: &[Id]) -> Id {
            self.node(MdNode::Tuple(ids.to_vec()))
        }

        // A decimal operand is an integer, #N a node reference, and - null.
        fn row(&mut self, text: &str) -> Id {
            let ids: Vec<_> = text
                .split_whitespace()
                .map(|s| {
                    if s == "-" {
                        None
                    } else if let Some(n) = s.strip_prefix('#') {
                        Some(n.parse().unwrap())
                    } else if let Ok(n) = s.parse::<i64>() {
                        let val_id = self.values.len() as u32;
                        self.values.push(AirValue {
                            constant: Some(if n == 0 {
                                AirConstant::Null
                            } else {
                                AirConstant::Int(n)
                            }),
                            ..AirValue::ssa(AirType::Int(32))
                        });
                        self.node(MdNode::Value { _ty_id: 0, val_id })
                    } else {
                        self.node(MdNode::String(s.into()))
                    }
                })
                .collect();
            self.tuple(&ids)
        }

        fn named(&mut self, key: &str, id: Id) {
            self.named.entry(key.into()).or_default().push(id.unwrap());
        }

        fn table(&self) -> Table<'_> {
            Table {
                nodes: &self.nodes,
                values: &self.values,
                named: &self.named,
                functions: std::slice::from_ref(&self.function),
            }
        }
    }

    #[test]
    fn workgroup_limit_allows_smaller_dispatches() {
        let mut f = Fixture::new();
        let max = f.row("air.max_total_threads_per_threadgroup 256");
        let ep = f.tuple(&[Some(0), None, None, max]);
        f.named("air.kernel", ep);
        let md = f.table().decode().unwrap();
        assert_eq!(md.entries[0].workgroup_size, None);
        assert_eq!(md.entries[0].max_total_threads_per_threadgroup, Some(256));
    }

    #[test]
    fn resources_workgroup_attributes_and_function_constants() {
        let mut f = Fixture::new();
        let scratch = f.row("0 air.buffer air.location_index 2 1 air.arg_type_size 16 air.arg_type_align_size 16 air.arg_name scratch");
        let buf = f.row("1 air.buffer air.location_index 3 0 air.read_write air.address_space 2 air.buffer_size 64");
        let tex = f.row("2 air.texture air.location_index 1 4 air.sample");
        let sampler = f.row("3 air.sampler air.location_index 2 1");
        let tg = f.row("4 air.threadgroup air.write");
        let gid = f.row("5 air.thread_position_in_grid");
        let args = f.tuple(&[scratch, buf, tex, sampler, tg, gid]);
        let size = f.row("reqd_work_group_size 8 4 0");
        let max = f.row("air.max_total_threads_per_threadgroup 256");
        let ep = f.tuple(&[Some(0), None, args, size, max]);
        f.named("air.kernel", ep);
        for (name, operands) in [
            ("air.version", "2 8 0"),
            ("air.language_version", "Metal 4 0 1"),
            ("air.function_constants", "#0 uint count 3 0"),
            ("air.function_constants", "#0 12"),
        ] {
            let t = f.row(operands);
            f.named(name, t);
        }
        let md = f.table().decode().unwrap();
        assert_eq!(md.air_version, [2, 8, 0]);
        assert_eq!(md.language.as_deref(), Some("Metal"));
        assert_eq!(md.language_version, [4, 0, 1]);
        assert_eq!(md.function_constants[0].name.as_deref(), Some("count"));
        assert_eq!(md.function_constants[1].index, 12);
        let ep = &md.entries[0];
        assert_eq!(ep.stage, Stage::Compute);
        assert_eq!(ep.workgroup_size, Some([8, 4, 1]));
        assert_eq!(ep.max_total_threads_per_threadgroup, Some(256));
        let a = &ep.args;
        assert_eq!(a[0].semantic, ArgSemantic::Threadgroup);
        assert_eq!(a[0].arg.address_space, 3);
        assert_eq!(a[0].arg.name, "scratch");
        assert_eq!((a[0].arg.type_size, a[0].arg.type_align), (16, 16));
        assert_eq!(a[1].arg.address_space, 2);
        assert_eq!(a[1].arg.access, AirAccess::ReadWrite);
        assert_eq!((a[1].buffer_size, a[1].array_size), (64, 1));
        assert_eq!(a[2].array_size, 4);
        assert!(a[2].sampled);
        assert_eq!(a[3].arg.kind, AirArgKind::Sampler);
        assert_eq!(a[4].arg.access, AirAccess::Write);
        assert_eq!(a[4].arg.address_space, 3);
        assert_eq!(a[5].arg.kind, AirArgKind::ThreadPositionInGrid);
    }

    #[test]
    fn explicit_locations_take_priority_and_sample_is_contextual() {
        let mut f = Fixture::new();
        let uv = f.row("0 air.fragment_input user(uv) air.sample air.no_perspective air.interpolation_function");
        let explicit = f.row("1 air.fragment_input 0 air.flat");
        let col = f.row("2 air.fragment_input generated(col) air.centroid air.perspective");
        let pos = f.row("3 air.position air.center air.arg_unused");
        let args = f.tuple(&[uv, explicit, col, pos]);
        let color =
            f.row("air.render_target 3 0 air.dual_source_blending air.arg_type_name float4");
        let depth = f.row("air.depth air.depth_qualifier air.greater");
        let outputs = f.tuple(&[color, depth]);
        let early = f.row("air.early_fragment_tests");
        let ep = f.tuple(&[Some(0), outputs, args, early]);
        f.named("air.fragment", ep);
        let md = f.table().decode().unwrap();
        let ep = &md.entries[0];
        assert!(ep.early_fragment_tests);
        let a = &ep.args;
        assert_eq!(a[0].varying.location, Some(1));
        assert_eq!(a[0].varying.attribute, "user(uv)");
        assert_eq!(a[0].interpolation_location, InterpolationLocation::Sample);
        assert!(!a[0].sampled && a[0].interpolation_function);
        assert_eq!(a[0].interpolation, Interpolation::NoPerspective);
        assert_eq!(a[1].interpolation, Interpolation::Flat);
        assert!(a[1].varying.explicit);
        assert_eq!(a[2].varying.location, Some(2));
        assert_eq!(a[2].interpolation_location, InterpolationLocation::Centroid);
        assert_eq!(a[3].arg.kind, AirArgKind::FragmentPosition);
        assert!(a[3].unused);
        assert_eq!((ep.outputs[0].index, ep.outputs[0].blend_index), (3, 1));
        assert_eq!(ep.outputs[0].type_name, "float4");
        assert_eq!(ep.outputs[1].depth_qualifier, DepthQualifier::Greater);
    }

    #[test]
    fn vertex_attributes_and_gl_slots() {
        let mut f = Fixture::new();
        let vertex = f.row("0 air.vertex_input air.location_index 6 1");
        let uniform = f.row("1 air.uniform air.binding 7");
        let buffer = f.row("2 air.buffer air.location_index 18 1");
        let feedback = f.row("3 air.vertex_transform_feedback 5");
        let args = f.tuple(&[vertex, uniform, buffer, feedback]);
        let pos = f.row("air.position");
        let attr = f.row("air.vertex_output user(uv)");
        let fixed = f.row("air.vertex_output 0");
        let out = f.tuple(&[pos, attr, fixed]);
        let ep = f.tuple(&[Some(0), out, args]);
        f.named("air.vertex", ep);
        let md = f.table().decode().unwrap();
        let ep = &md.entries[0];
        assert_eq!(ep.args[0].varying.location, Some(6));
        assert_eq!(ep.args[1].arg.name, "vs_ubo_7");
        assert_eq!(ep.args[1].arg.buffer_index, 19);
        assert_eq!(ep.args[3].arg.name, "tf_buffer_5");
        assert_eq!(ep.args[3].arg.buffer_index, 20);
        assert_eq!(ep.outputs[0].semantic, OutputSemantic::Position);
        assert_eq!(ep.outputs[1].varying.location, Some(1));
        assert_eq!(ep.outputs[2].varying.location, Some(0));
    }

    #[test]
    fn inline_arrays_and_indirect_layouts() {
        let mut f = Fixture::new();
        let tex = f.row("air.texture air.location_index 0 2").unwrap();
        let child = f
            .row(&format!("0 8 0 texture tex air.indirect_argument #{tex}"))
            .unwrap();
        let nested = f.row(&format!("air.indirect_buffer air.location_index 9 1 air.struct_type_info #{child} air.arg_type_align_size 16")).unwrap();
        let root = f.row(&format!("air.struct_type_info #{child} 8 16 2 Group groups air.indirect_argument 3 40 8 0 ptr nested air.indirect_argument #{nested}"));
        let t = f.table();
        let layout = LayoutReader::new(&t).read(root, 49, 16, 0).unwrap();
        assert_eq!((layout.encoded_length, layout.alignment), (64, 16));
        let coords: Vec<_> = layout
            .slots
            .iter()
            .map(|s| (s.arg_index, s.byte_offset))
            .collect();
        assert_eq!(coords, [(3, 8), (4, 16), (5, 24), (6, 32), (9, 40)]);
        assert_eq!(layout.slots[0].kind, SlotKind::Texture);
        let indirect = &layout.slots[4];
        assert_eq!(indirect.kind, SlotKind::IndirectBuffer);
        let inner = indirect.nested.as_ref().unwrap();
        assert_eq!(inner.slots.len(), 2);
        assert_eq!(inner.encoded_length, 16);
    }

    #[test]
    fn rejects_layout_cycles_and_overflow() {
        let mut f = Fixture::new();
        let cycle = f.node(MdNode::Other);
        let tuple = f.row("air.struct_type_info #1 0 8 1 T val air.indirect_argument 0");
        f.nodes[1] = f.nodes[tuple.unwrap()].clone();
        let huge = f.row("0 16 4294967295 T val");
        let t = f.table();
        for id in [cycle, huge, None] {
            assert!(LayoutReader::new(&t).read(id, 0, 8, 0).is_err());
        }
        assert!(LayoutReader::new(&t).read(huge, 0, 12, 0).is_err());
    }

    #[test]
    fn invalid_references_are_skipped_and_prototypes_are_excluded_from_fallback() {
        let mut f = Fixture::new();
        let invalid = f.row("- #99 #0");
        f.named("air.vertex", invalid);
        f.named("air.kernel", Some(usize::MAX));
        let md = f.table().decode().unwrap();
        assert_eq!(md.entries.len(), 1);
        assert_eq!(md.entries[0].stage, Stage::Compute);
        assert_eq!(md.air_version, [2, 4, 0]);
        f.function.is_proto = true;
        assert!(f.table().decode().is_err());
        assert!(parse_air_metadata(b"bad bitcode").is_err());
    }

    #[test]
    fn captured_graphics_and_threadgroup_bindings_if_present() {
        let Some(home) = std::env::var_os("HOME") else {
            return;
        };
        let root = std::path::PathBuf::from(home).join("nvd-build");
        for (path, stage) in [
            ("air-3d-probe/vs_main.air", Stage::Vertex),
            ("air-3d-probe/fs_main.air", Stage::Fragment),
            ("air-3d-probe/fs_mrt_depth.air", Stage::Fragment),
            ("air-tests/threadgroup_args.air", Stage::Compute),
        ] {
            let Ok(data) = std::fs::read(root.join(path)) else {
                continue;
            };
            let metadata = parse_air_metadata(&data).unwrap();
            let ep = &metadata.entries[0];
            assert_eq!(ep.stage, stage);
            match stage {
                Stage::Vertex => {
                    assert_eq!(ep.args[1].varying.location, Some(1));
                    assert_eq!(ep.outputs[1].varying.attribute, "generated(2uvDv2_f)");
                    let layout = reflect_air_arg_buffer(&data, Some("vs_main"), 0).unwrap();
                    assert_eq!((layout.encoded_length, layout.alignment), (80, 16));
                    assert!(reflect_air_arg_buffer(&data, Some("absent"), 0).is_err());
                }
                Stage::Fragment => {
                    assert_eq!(ep.args[2].interpolation, Interpolation::Flat);
                    assert!(ep.args[3].sampled);
                    assert_eq!(ep.args[4].semantic, ArgSemantic::Sampler);
                    assert_eq!(ep.outputs[0].semantic, OutputSemantic::RenderTarget);
                    if ep.name == "fs_mrt_depth" {
                        assert_eq!(ep.outputs[1].semantic, OutputSemantic::Depth);
                    }
                }
                Stage::Compute => {
                    let ir = crate::parser::parse_air_module(&data).unwrap();
                    let kernel = &ir.kernels[0];
                    assert!(metadata.for_kernel(kernel).is_some());
                    assert_eq!(ep.args[3].semantic, ArgSemantic::Threadgroup);
                    assert_eq!(ep.args[3].arg.value_id, kernel.args[3].value_id);
                    assert_eq!(ep.args[3].arg.buffer_index, 2);
                }
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn captured_compute_metadata_if_present() {
        let home = std::env::var("HOME").unwrap_or_default();
        let path = format!("{home}/nvd-build/air-tests/vec_add.air");
        let Ok(data) = std::fs::read(path) else {
            return;
        };
        let metadata = parse_air_metadata(&data).expect("captured AIR metadata");
        let entry = metadata
            .entries
            .iter()
            .find(|e| e.name == "vec_add")
            .expect("vec_add entry");
        assert_eq!(entry.stage, Stage::Compute);
        assert_eq!(entry.args.len(), 4);
        assert_eq!(entry.args[0].semantic, ArgSemantic::Buffer);
        assert_eq!(entry.args[3].semantic, ArgSemantic::ThreadPositionInGrid);
    }
}
