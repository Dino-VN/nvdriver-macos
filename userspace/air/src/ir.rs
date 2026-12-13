// SPDX-License-Identifier: MIT
//
// Decoded LLVM / Apple AIR IR representation and human-readable dumper.

#![forbid(unsafe_code)]

use std::fmt::Write;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AirType {
    Void,
    Int(u32),
    Half,
    BFloat,
    Float,
    Double,
    Pointer {
        pointee: Box<AirType>,
        addr_space: u32,
    },
    Vector {
        elem: Box<AirType>,
        len: u32,
    },
    Array {
        elem: Box<AirType>,
        len: u64,
    },
    Struct {
        name: Option<String>,
        fields: Vec<AirType>,
        packed: bool,
    },
    Function {
        ret: Box<AirType>,
        params: Vec<AirType>,
        vararg: bool,
    },
    Label,
    Opaque,
}

impl AirType {
    pub fn byte_size(&self) -> u32 {
        match self {
            AirType::Void | AirType::Label | AirType::Opaque | AirType::Function { .. } => 0,
            AirType::Int(bits) => (*bits).div_ceil(8),
            AirType::Half | AirType::BFloat => 2,
            AirType::Float => 4,
            AirType::Double => 8,
            AirType::Pointer { .. } => 8,
            AirType::Vector { elem, len } => elem.byte_size().saturating_mul(*len),
            AirType::Array { elem, len } => elem
                .byte_size()
                .saturating_mul(u32::try_from(*len).unwrap_or(u32::MAX)),
            AirType::Struct { fields, .. } => fields
                .iter()
                .fold(0u32, |size, field| size.saturating_add(field.byte_size())),
        }
    }

    // AIR 2.8 target datalayout, measured in the offline MSL pipeline.
    // Vectors use the next power-of-two storage size (v96:128:128, etc.).
    pub(crate) fn storage_layout(&self) -> Option<(u32, u32)> {
        match self {
            AirType::Int(1 | 8 | 16 | 32 | 64)
            | AirType::Half
            | AirType::BFloat
            | AirType::Float
            | AirType::Double
            | AirType::Pointer { .. } => {
                let size = self.byte_size();
                Some((size, size))
            }
            AirType::Vector { elem, len } if *len > 0 => {
                let size = if **elem == AirType::Int(1) {
                    len.div_ceil(8)
                } else {
                    let (elem_size, _) = elem.storage_layout()?;
                    elem_size.checked_mul(*len)?
                };
                let size = size.checked_next_power_of_two()?;
                Some((size, size))
            }
            AirType::Array { elem, len } => {
                let (stride, align) = elem.storage_layout()?;
                Some((stride.checked_mul(u32::try_from(*len).ok()?)?, align))
            }
            _ => None,
        }
    }

    pub(crate) fn gep_index_types(&self) -> impl Iterator<Item = &AirType> {
        std::iter::successors(Some(self), |ty| match ty {
            AirType::Array { elem, .. } | AirType::Vector { elem, .. } => Some(elem.as_ref()),
            _ => None,
        })
    }

    pub fn is_float_or_float_vec(&self) -> bool {
        match self {
            AirType::Half | AirType::BFloat | AirType::Float | AirType::Double => true,
            AirType::Vector { elem, .. } => elem.is_float_or_float_vec(),
            _ => false,
        }
    }

    pub fn is_bfloat_or_bfloat_vec(&self) -> bool {
        match self {
            AirType::BFloat => true,
            AirType::Vector { elem, .. } => elem.is_bfloat_or_bfloat_vec(),
            _ => false,
        }
    }

    pub fn format_ir(&self) -> String {
        match self {
            AirType::Void => "void".to_string(),
            AirType::Int(w) => format!("i{}", w),
            AirType::Half => "half".to_string(),
            AirType::BFloat => "bfloat".to_string(),
            AirType::Float => "float".to_string(),
            AirType::Double => "double".to_string(),
            AirType::Pointer {
                pointee,
                addr_space,
            } => {
                if *addr_space == 0 {
                    format!("{}*", pointee.format_ir())
                } else {
                    format!("{} addrspace({})*", pointee.format_ir(), addr_space)
                }
            }
            AirType::Vector { elem, len } => format!("<{} x {}>", len, elem.format_ir()),
            AirType::Array { elem, len } => format!("[{} x {}]", len, elem.format_ir()),
            AirType::Struct {
                name,
                fields,
                packed,
            } => {
                if let Some(n) = name {
                    format!("%{}", n)
                } else {
                    let inner: Vec<String> = fields.iter().map(|f| f.format_ir()).collect();
                    if *packed {
                        format!("<{{ {} }}>", inner.join(", "))
                    } else {
                        format!("{{ {} }}", inner.join(", "))
                    }
                }
            }
            AirType::Function {
                ret,
                params,
                vararg,
            } => {
                let mut p: Vec<String> = params.iter().map(|t| t.format_ir()).collect();
                if *vararg {
                    p.push("...".to_string());
                }
                format!("{} ({})", ret.format_ir(), p.join(", "))
            }
            AirType::Label => "label".to_string(),
            AirType::Opaque => "opaque".to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum AirConstant {
    Null,
    Undef,
    Int(i64),
    Float32(f32),
    Float64(f64),
    Float16Bits(u16),
    Aggregate(Vec<u32>),
    Data(Vec<u64>),
    Gep {
        src_elem_ty: AirType,
        ptr: u32,
        indices: Vec<u32>,
    },
    Unsupported(u32),
}

impl AirConstant {
    pub(crate) fn scalar_bits(&self) -> Option<u64> {
        match self {
            Self::Null => Some(0),
            Self::Int(value) => Some(*value as u64),
            Self::Float32(value) => Some(value.to_bits() as u64),
            Self::Float64(value) => Some(value.to_bits()),
            Self::Float16Bits(value) => Some(*value as u64),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AirGlobal {
    pub align: u32,
    pub initializer: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct AirValue {
    pub ty: AirType,
    pub constant: Option<AirConstant>,
    pub name: Option<String>,
    pub func_name: Option<String>,
    pub global: Option<AirGlobal>,
}

impl AirValue {
    pub(crate) fn ssa(ty: AirType) -> Self {
        Self {
            ty,
            constant: None,
            name: None,
            func_name: None,
            global: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AirArgKind {
    Unknown,
    Buffer,
    ThreadPositionInGrid,
    ThreadPositionInThreadgroup,
    ThreadgroupPositionInGrid,
    ThreadsPerThreadgroup,
    ThreadIndexInThreadgroup,
    VertexId,
    InstanceId,
    FragmentPosition,
    Texture,
    Sampler,
    ThreadIndexInSimdgroup,
    SimdgroupsPerThreadgroup,
    SimdgroupIndexInThreadgroup,
    ThreadsPerSimdgroup,
    ThreadIndexInQuadgroup,
    QuadgroupsPerThreadgroup,
    QuadgroupIndexInThreadgroup,
    ThreadsPerQuadgroup,
    ObjectPayload,
    MeshGridProperties,
    Mesh,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum AirStage {
    Compute = 0,
    Vertex = 1,
    Fragment = 2,
    Mesh = 3,
    Object = 4,
}

impl AirStage {
    pub fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::Compute),
            1 => Some(Self::Vertex),
            2 => Some(Self::Fragment),
            3 => Some(Self::Mesh),
            4 => Some(Self::Object),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AirMeshTopology {
    Point,
    Line,
    #[default]
    Triangle,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AirMeshMetadata {
    pub max_vertices: u32,
    pub max_primitives: u32,
    pub topology: AirMeshTopology,
    pub payload_size: u32,
    pub payload_align: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AirAccess {
    Unknown,
    Read,
    Write,
    ReadWrite,
}

#[derive(Debug, Clone)]
pub struct AirArg {
    pub arg_index: u32,
    pub value_id: u32,
    pub kind: AirArgKind,
    pub buffer_index: u32,
    pub address_space: u32,
    pub access: AirAccess,
    pub type_size: u32,
    pub type_align: u32,
    pub ty: AirType,
    pub name: String,
    pub type_name: String,
}

#[derive(Debug, Clone)]
pub enum AirInstrKind {
    BinOp {
        opcode: u32,
        lhs: u32,
        rhs: u32,
        flags: u32,
    },
    FNeg {
        src: u32,
        flags: u32,
    },
    Freeze {
        src: u32,
    },
    Cast {
        opcode: u32,
        src: u32,
    },
    Gep {
        inbounds: bool,
        src_elem_ty: AirType,
        ptr: u32,
        indices: Vec<u32>,
    },
    Alloca {
        count: u32,
        align: u32,
    },
    Load {
        ptr: u32,
        align: u32,
        volatile: bool,
    },
    Store {
        ptr: u32,
        val: u32,
        align: u32,
        volatile: bool,
    },
    ICmp {
        pred: u32,
        lhs: u32,
        rhs: u32,
    },
    FCmp {
        pred: u32,
        lhs: u32,
        rhs: u32,
    },
    Br {
        true_bb: u32,
        false_bb: Option<u32>,
        cond: Option<u32>,
    },
    Switch {
        selector: u32,
        default: u32,
        /// Zero-extended bit patterns at the selector width and destination IDs.
        cases: Vec<(u64, u32)>,
    },
    Unreachable,
    Ret {
        val: Option<u32>,
    },
    Select {
        cond: u32,
        true_val: u32,
        false_val: u32,
    },
    Phi {
        incoming: Vec<(u32, u32)>, // (val_id, bb_idx)
    },
    InsertValue {
        aggregate: u32,
        value: u32,
        indices: Vec<u32>,
    },
    ExtractValue {
        aggregate: u32,
        indices: Vec<u32>,
    },
    ExtractElement {
        vec: u32,
        idx: u32,
    },
    InsertElement {
        vec: u32,
        elt: u32,
        idx: u32,
    },
    ShuffleVector {
        lhs: u32,
        rhs: u32,
        mask: u32,
    },
    Call {
        callee_name: String,
        args: Vec<u32>,
        flags: u32,
    },
    Unknown {
        record_code: u32,
        ops: Vec<u64>,
    },
}

impl AirInstrKind {
    pub(crate) fn is_terminator(&self) -> bool {
        matches!(
            self,
            Self::Br { .. } | Self::Switch { .. } | Self::Unreachable | Self::Ret { .. }
        )
    }
}

#[derive(Debug, Clone)]
pub struct AirInstr {
    pub result_id: Option<u32>,
    pub result_ty: AirType,
    pub kind: AirInstrKind,
}

#[derive(Debug, Clone)]
pub struct AirBlock {
    pub id: u32,
    pub instrs: Vec<AirInstr>,
}

#[derive(Debug, Clone)]
pub struct AirKernel {
    pub name: String,
    /// 0 = compute, 1 = vertex, 2 = fragment, 3 = mesh, 4 = object (named AIR metadata).
    pub stage: u32,
    /// Single position (1) or color-0 (2) output; zero means unsupported shape.
    pub output_kind: u32,
    pub func_value_id: u32,
    pub args: Vec<AirArg>,
    pub blocks: Vec<AirBlock>,
    /// Complete value table in scope for this function:
    /// module values (globals/functions/constants) followed by function args and SSA instructions.
    pub values: Vec<AirValue>,
    /// Meshlet / object payload metadata populated for `[[mesh]]` and `[[object]]` entries.
    pub mesh_info: Option<AirMeshMetadata>,
}

impl AirKernel {
    pub fn stage_enum(&self) -> Option<AirStage> {
        AirStage::from_u32(self.stage)
    }
}

#[derive(Debug, Clone)]
pub struct AirModule {
    pub target_triple: String,
    pub data_layout: String,
    pub air_version: Option<(u32, u32, u32)>,
    pub kernels: Vec<AirKernel>,
}

fn binop_name(opcode: u32, is_fp: bool) -> &'static str {
    match (opcode, is_fp) {
        (0, false) => "add",
        (0, true) => "fadd",
        (1, false) => "sub",
        (1, true) => "fsub",
        (2, false) => "mul",
        (2, true) => "fmul",
        (3, false) => "udiv",
        (4, false) => "sdiv",
        (4, true) => "fdiv",
        (5, false) => "urem",
        (6, false) => "srem",
        (6, true) => "frem",
        (7, _) => "shl",
        (8, _) => "lshr",
        (9, _) => "ashr",
        (10, _) => "and",
        (11, _) => "or",
        (12, _) => "xor",
        _ => "binop?",
    }
}

fn cast_name(opcode: u32) -> &'static str {
    match opcode {
        0 => "trunc",
        1 => "zext",
        2 => "sext",
        3 => "fptoui",
        4 => "fptosi",
        5 => "uitofp",
        6 => "sitofp",
        7 => "fptrunc",
        8 => "fpext",
        9 => "ptrtoint",
        10 => "inttoptr",
        11 => "bitcast",
        12 => "addrspacecast",
        _ => "cast?",
    }
}

impl AirModule {
    pub fn dump_ir(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "; target triple = \"{}\"", self.target_triple);
        if !self.data_layout.is_empty() {
            let _ = writeln!(out, "; target datalayout = \"{}\"", self.data_layout);
        }
        if let Some((maj, min, pat)) = self.air_version {
            let _ = writeln!(out, "; air.version = {}.{}.{}", maj, min, pat);
        }

        for k in &self.kernels {
            let stage_kw = match k.stage {
                3 => "mesh",
                4 => "object",
                _ => "kernel",
            };
            let _ = writeln!(out, "\ndefine {stage_kw} void @{} (", k.name);
            if let Some(m) = &k.mesh_info {
                let _ = writeln!(
                    out,
                    "  ; mesh_info: max_vertices={} max_primitives={} topology={:?} payload_size={} payload_align={}",
                    m.max_vertices, m.max_primitives, m.topology, m.payload_size, m.payload_align
                );
            }
            for arg in &k.args {
                let kind_str = match arg.kind {
                    AirArgKind::Buffer => format!(
                        "[[buffer({}), addrspace({}), access={:?}]]",
                        arg.buffer_index, arg.address_space, arg.access
                    ),
                    AirArgKind::ThreadPositionInGrid => "[[thread_position_in_grid]]".to_string(),
                    AirArgKind::ThreadPositionInThreadgroup => {
                        "[[thread_position_in_threadgroup]]".to_string()
                    }
                    AirArgKind::ThreadgroupPositionInGrid => {
                        "[[threadgroup_position_in_grid]]".to_string()
                    }
                    AirArgKind::ThreadsPerThreadgroup => "[[threads_per_threadgroup]]".to_string(),
                    AirArgKind::ThreadIndexInThreadgroup => {
                        "[[thread_index_in_threadgroup]]".to_string()
                    }
                    AirArgKind::Unknown => "[[unknown]]".to_string(),
                    AirArgKind::FragmentPosition => "[[position]]".to_string(),
                    AirArgKind::VertexId => "[[vertex_id]]".to_string(),
                    AirArgKind::InstanceId => "[[instance_id]]".to_string(),
                    AirArgKind::Texture => format!("[[texture({})]]", arg.buffer_index),
                    AirArgKind::Sampler => format!("[[sampler({})]]", arg.buffer_index),
                    AirArgKind::ThreadIndexInSimdgroup => {
                        "[[thread_index_in_simdgroup]]".to_string()
                    }
                    AirArgKind::SimdgroupsPerThreadgroup => {
                        "[[simdgroups_per_threadgroup]]".to_string()
                    }
                    AirArgKind::SimdgroupIndexInThreadgroup => {
                        "[[simdgroup_index_in_threadgroup]]".to_string()
                    }
                    AirArgKind::ThreadsPerSimdgroup => "[[threads_per_simdgroup]]".to_string(),
                    AirArgKind::ThreadIndexInQuadgroup => {
                        "[[thread_index_in_quadgroup]]".to_string()
                    }
                    AirArgKind::QuadgroupsPerThreadgroup => {
                        "[[quadgroups_per_threadgroup]]".to_string()
                    }
                    AirArgKind::QuadgroupIndexInThreadgroup => {
                        "[[quadgroup_index_in_threadgroup]]".to_string()
                    }
                    AirArgKind::ThreadsPerQuadgroup => "[[threads_per_quadgroup]]".to_string(),
                    AirArgKind::ObjectPayload => "[[payload]]".to_string(),
                    AirArgKind::MeshGridProperties => "[[mesh_grid_properties]]".to_string(),
                    AirArgKind::Mesh => "[[mesh]]".to_string(),
                };
                let _ = writeln!(
                    out,
                    "  {} %{} /* {} : {} */ {}",
                    arg.ty.format_ir(),
                    arg.value_id,
                    arg.name,
                    arg.type_name,
                    kind_str
                );
            }
            let _ = writeln!(out, ") {{");

            for bb in &k.blocks {
                let _ = writeln!(out, "bb{}:", bb.id);
                for ins in &bb.instrs {
                    let prefix = match ins.result_id {
                        Some(id) => format!("  %{} = ", id),
                        None => "  ".to_string(),
                    };
                    match &ins.kind {
                        AirInstrKind::BinOp {
                            opcode,
                            lhs,
                            rhs,
                            flags,
                        } => {
                            let op = binop_name(*opcode, ins.result_ty.is_float_or_float_vec());
                            let _ = writeln!(
                                out,
                                "{}{} {} %{}, %{} ; flags={}",
                                prefix,
                                op,
                                ins.result_ty.format_ir(),
                                lhs,
                                rhs,
                                flags
                            );
                        }
                        AirInstrKind::FNeg { src, flags } => {
                            let _ = writeln!(out, "{prefix}fneg %{src} ; flags={flags}");
                        }
                        AirInstrKind::Freeze { src } => {
                            let _ = writeln!(out, "{prefix}freeze %{src}");
                        }
                        AirInstrKind::Cast { opcode, src } => {
                            let _ = writeln!(
                                out,
                                "{}{} %{} to {}",
                                prefix,
                                cast_name(*opcode),
                                src,
                                ins.result_ty.format_ir()
                            );
                        }
                        AirInstrKind::Gep {
                            inbounds,
                            src_elem_ty,
                            ptr,
                            indices,
                        } => {
                            let idxs: Vec<String> =
                                indices.iter().map(|i| format!("%{}", i)).collect();
                            let _ = writeln!(
                                out,
                                "{}getelementptr {}{}, %{}, {}",
                                prefix,
                                if *inbounds { "inbounds " } else { "" },
                                src_elem_ty.format_ir(),
                                ptr,
                                idxs.join(", ")
                            );
                        }
                        AirInstrKind::Alloca { count, align } => {
                            let AirType::Pointer { pointee, .. } = &ins.result_ty else {
                                unreachable!("alloca result is a pointer");
                            };
                            let _ = writeln!(
                                out,
                                "{}alloca {}, %{}, align {}",
                                prefix,
                                pointee.format_ir(),
                                count,
                                align
                            );
                        }
                        AirInstrKind::Load { ptr, align, .. } => {
                            let _ = writeln!(
                                out,
                                "{}load {}, %{}, align {}",
                                prefix,
                                ins.result_ty.format_ir(),
                                ptr,
                                align
                            );
                        }
                        AirInstrKind::Store {
                            ptr, val, align, ..
                        } => {
                            let _ = writeln!(
                                out,
                                "{}store %{}, %{}, align {}",
                                prefix, val, ptr, align
                            );
                        }
                        AirInstrKind::ICmp { pred, lhs, rhs } => {
                            let _ =
                                writeln!(out, "{}icmp pred({}) %{}, %{}", prefix, pred, lhs, rhs);
                        }
                        AirInstrKind::FCmp { pred, lhs, rhs } => {
                            let _ =
                                writeln!(out, "{}fcmp pred({}) %{}, %{}", prefix, pred, lhs, rhs);
                        }
                        AirInstrKind::Br {
                            true_bb,
                            false_bb,
                            cond,
                        } => {
                            if let (Some(c), Some(fbb)) = (cond, false_bb) {
                                let _ = writeln!(
                                    out,
                                    "{}br i1 %{}, label %bb{}, label %bb{}",
                                    prefix, c, true_bb, fbb
                                );
                            } else {
                                let _ = writeln!(out, "{}br label %bb{}", prefix, true_bb);
                            }
                        }
                        AirInstrKind::Switch {
                            selector,
                            default,
                            cases,
                        } => {
                            let _ = write!(out, "{prefix}switch %{selector}, label %bb{default} [");
                            for (value, dest) in cases {
                                let _ = write!(out, " {value}, label %bb{dest}");
                            }
                            let _ = writeln!(out, " ]");
                        }
                        AirInstrKind::Unreachable => {
                            let _ = writeln!(out, "{prefix}unreachable");
                        }
                        AirInstrKind::Ret { val } => {
                            if let Some(v) = val {
                                let _ = writeln!(out, "{}ret %{}", prefix, v);
                            } else {
                                let _ = writeln!(out, "{}ret void", prefix);
                            }
                        }
                        AirInstrKind::Select {
                            cond,
                            true_val,
                            false_val,
                        } => {
                            let _ = writeln!(
                                out,
                                "{}select i1 %{}, %{}, %{}",
                                prefix, cond, true_val, false_val
                            );
                        }
                        AirInstrKind::Phi { incoming } => {
                            let pairs: Vec<String> = incoming
                                .iter()
                                .map(|(v, b)| format!("[ %{}, %bb{} ]", v, b))
                                .collect();
                            let _ = writeln!(
                                out,
                                "{}phi {} {}",
                                prefix,
                                ins.result_ty.format_ir(),
                                pairs.join(", ")
                            );
                        }
                        AirInstrKind::InsertValue { aggregate, value, indices } => {
                            let _ = writeln!(out, "{}insertvalue %{}, %{}, {:?}", prefix, aggregate, value, indices);
                        }
                        AirInstrKind::ExtractValue { aggregate, indices } => {
                            let _ = writeln!(out, "{}extractvalue %{}, {:?}", prefix, aggregate, indices);
                        }
                        AirInstrKind::ExtractElement { vec, idx } => {
                            let _ = writeln!(out, "{}extractelement %{}, %{}", prefix, vec, idx);
                        }
                        AirInstrKind::InsertElement { vec, elt, idx } => {
                            let _ = writeln!(
                                out,
                                "{}insertelement %{}, %{}, %{}",
                                prefix, vec, elt, idx
                            );
                        }
                        AirInstrKind::ShuffleVector { lhs, rhs, mask } => {
                            let _ = writeln!(
                                out,
                                "{}shufflevector %{}, %{}, %{}",
                                prefix, lhs, rhs, mask
                            );
                        }
                        AirInstrKind::Call {
                            callee_name, args, ..
                        } => {
                            let a: Vec<String> = args.iter().map(|v| format!("%{}", v)).collect();
                            let _ = writeln!(
                                out,
                                "{}call {} @{}({})",
                                prefix,
                                ins.result_ty.format_ir(),
                                callee_name,
                                a.join(", ")
                            );
                        }
                        AirInstrKind::Unknown { record_code, ops } => {
                            let _ = writeln!(
                                out,
                                "{}; unknown instr code={} ops={:?}",
                                prefix, record_code, ops
                            );
                        }
                    }
                }
            }
            let _ = writeln!(out, "}}");
        }
        out
    }
}
