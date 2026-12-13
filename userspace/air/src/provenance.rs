// SPDX-License-Identifier: BSD-3-Clause
// Adapted from lzhoang2801/NVDriver, src/userspace/nvair2nir/src/air_provenance.cpp.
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

//! Intraprocedural AIR analysis. IDs index the kernel's value table. A load
//! of a resource starts a fresh root, retaining the descriptor's location
//! without confusing writes to the resource with writes to its container.

#![forbid(unsafe_code)]

use crate::ir::{
    AirAccess, AirArg, AirArgKind, AirConstant, AirInstrKind as Op, AirKernel, AirType,
};
use std::collections::{BTreeSet, VecDeque};

// air_to_nir_internal.hpp, kAddrSpace*. Keep unknown spaces distinguishable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressSpace {
    Private,
    Device,
    Constant,
    Threadgroup,
    ObjectPayload,
    Mesh,
    Other(u32),
}

impl From<u32> for AddressSpace {
    fn from(value: u32) -> Self {
        match value {
            0 => Self::Private,
            1 => Self::Device,
            2 => Self::Constant,
            3 => Self::Threadgroup,
            6 => Self::ObjectPayload,
            7 => Self::Mesh,
            n => Self::Other(n),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Resource {
    Buffer,
    Threadgroup,
    Texture,
    Sampler,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Argument {
        resource: Resource,
        slot: u32,
    },
    Global,
    Alloca,
    /// SSA address of a pointer or handle loaded from memory. Resolve that
    /// address with Provenance::get to recover the argument buffer and offset.
    Indirect {
        address: u32,
        resource: Resource,
    },
    StageInput,
    Integer,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pointer {
    /// All possible non-null base value IDs, including both arms of a merge.
    pub roots: BTreeSet<u32>,
    pub space: AddressSpace,
    pub offset: Option<i64>,
    /// Guaranteed power-of-two byte alignment, capped at 16 as in air_provenance.cpp.
    pub alignment: u32,
    pub read_only: bool,
    pub nullable: bool,
    pub component: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConstantBuffer {
    pub root: u32,
    pub slot: u32,
    pub bank: u8,
    pub bytes: u32,
}

#[derive(Debug)]
pub struct Provenance {
    pointers: Vec<Option<Pointer>>,
    origins: Vec<Option<Origin>>,
    pub written: BTreeSet<u32>,
    pub escaped: BTreeSet<u32>,
    pub constant_buffers: Vec<ConstantBuffer>,
}

impl Provenance {
    pub fn get(&self, id: u32) -> Option<&Pointer> {
        self.pointers.get(id as usize)?.as_ref()
    }

    /// No unique origin survives a merge of distinct bindings.
    pub fn origin(&self, id: u32) -> Option<Origin> {
        let roots = &self.get(id)?.roots;
        if roots.len() != 1 {
            return None;
        }
        self.origins[*roots.first()? as usize]
    }

    pub fn promotable_alloca(&self, id: u32) -> bool {
        self.origins.get(id as usize) == Some(&Some(Origin::Alloca)) && !self.escaped.contains(&id)
    }
}

fn pointer_type(ty: &AirType) -> Option<(&AirType, AddressSpace)> {
    match ty {
        AirType::Pointer {
            pointee,
            addr_space,
        } => Some((pointee, (*addr_space).into())),
        _ => None,
    }
}

// air_to_nir.cpp, is_handle_pointer_type. Explicit argument semantics win
// over the named-pointee fallback, especially for opaque LLVM pointers.
fn resource_type(ty: &AirType, space: AddressSpace) -> Resource {
    if let Some((AirType::Struct { name: Some(n), .. }, _)) = pointer_type(ty) {
        let n = n.to_ascii_lowercase();
        if n.contains("texture") {
            return Resource::Texture;
        }
        if n.contains("sampler") {
            return Resource::Sampler;
        }
    }
    match space {
        AddressSpace::Threadgroup => Resource::Threadgroup,
        // AIR's opaque sampler handles use constant address space. Buffer
        // arguments are tagged explicitly in metadata and take precedence.
        AddressSpace::Constant => Resource::Sampler,
        _ => Resource::Buffer,
    }
}

pub(crate) fn binding(arg: &AirArg) -> Option<(Resource, AddressSpace)> {
    let space = if arg.address_space != 0 {
        arg.address_space.into()
    } else {
        pointer_type(&arg.ty).map_or(AddressSpace::Device, |(_, s)| s)
    };
    let kind = match arg.kind {
        AirArgKind::Texture => Resource::Texture,
        AirArgKind::Sampler => Resource::Sampler,
        AirArgKind::Buffer if space == AddressSpace::Threadgroup => Resource::Threadgroup,
        AirArgKind::Buffer => Resource::Buffer,
        AirArgKind::Unknown if pointer_type(&arg.ty).is_some() => resource_type(&arg.ty, space),
        _ => return None,
    };
    Some((kind, space))
}

pub(crate) fn integer(kernel: &AirKernel, id: u32) -> Option<i64> {
    match kernel.values.get(id as usize)?.constant.as_ref()? {
        AirConstant::Null => Some(0),
        AirConstant::Int(n) => Some(*n),
        _ => None,
    }
}

// ir.rs supplies AIR scalar/vector storage. Aggregate padding and field
// offsets follow air_bitcode.cpp, type_size_bytes and struct_field_offset.
pub(crate) fn layout(ty: &AirType) -> Option<(u32, u32)> {
    match ty {
        AirType::Struct { fields, packed, .. } => {
            let (end, align) = field_prefix(fields, *packed)?;
            Some((end.checked_next_multiple_of(align)?, align))
        }
        AirType::Array { elem, len } => {
            let (size, align) = layout(elem)?;
            Some((size.checked_mul(u32::try_from(*len).ok()?)?, align))
        }
        _ => ty.storage_layout(),
    }
}

pub(crate) fn field_prefix(fields: &[AirType], packed: bool) -> Option<(u32, u32)> {
    let (mut end, mut align) = (0u32, 1);
    for field in fields {
        let (size, a) = layout(field)?;
        let a = if packed { 1 } else { a };
        end = end.checked_next_multiple_of(a)?.checked_add(size)?;
        align = align.max(a);
    }
    Some((end, align))
}

fn factor(n: i64) -> u32 {
    1 << n.trailing_zeros().min(4)
}

#[derive(Clone, Copy, Debug)]
struct Offset {
    exact: Option<i64>,
    align: u32,
    component: Option<u32>,
}

fn gep(
    kernel: &AirKernel,
    mut ty: &AirType,
    indices: &[u32],
    alignments: &[u32],
) -> Option<Offset> {
    let mut off = Offset {
        exact: Some(0),
        align: 16,
        component: Some(0),
    };
    for (pos, &id) in indices.iter().enumerate() {
        let idx = integer(kernel, id);
        if pos > 0 {
            match ty {
                AirType::Struct { fields, packed, .. } => {
                    let i = usize::try_from(idx?).ok()?;
                    ty = fields.get(i)?;
                    let (end, _) = field_prefix(&fields[..i], *packed)?;
                    let a = if *packed { 1 } else { layout(ty)?.1 };
                    let delta = i64::from(end.checked_next_multiple_of(a)?);
                    off.align = off.align.min(factor(delta));
                    off.exact = off.exact.and_then(|v| v.checked_add(delta));
                    continue;
                }
                AirType::Vector { elem, .. } => {
                    off.component = idx
                        .and_then(|i| u32::try_from(i).ok())
                        .and_then(|i| off.component?.checked_add(i))
                        .filter(|&i| i < 4);
                    ty = elem;
                }
                AirType::Array { elem, .. } => ty = elem,
                _ => return None,
            }
        }
        let stride = i64::from(layout(ty)?.0);
        let multiple = *alignments.get(id as usize)?;
        off.align = off.align.min(factor(stride) * multiple);
        off.exact = off
            .exact
            .and_then(|v| v.checked_add(stride.checked_mul(idx?)?));
    }
    Some(off)
}

// LLVM bitcode opcode numbering follows ir.rs. Value IDs alone are edges,
// never block labels, extractvalue field numbers or immediate flags.
pub(crate) fn operands(op: &Op) -> Vec<u32> {
    match op {
        Op::BinOp { lhs, rhs, .. } | Op::FCmp { lhs, rhs, .. } | Op::ICmp { lhs, rhs, .. } => {
            vec![*lhs, *rhs]
        }
        Op::Cast { src, .. } | Op::FNeg { src, .. } | Op::Freeze { src } => vec![*src],
        Op::Gep { ptr, indices, .. } => std::iter::once(*ptr)
            .chain(indices.iter().copied())
            .collect(),
        Op::Alloca { count, .. } => vec![*count],
        Op::Load { ptr, .. } => vec![*ptr],
        Op::Store { ptr, val, .. } => vec![*ptr, *val],
        Op::Switch { selector, .. } => vec![*selector],
        Op::Unreachable => vec![],
        Op::Br { cond, .. } => cond.iter().copied().collect(),
        Op::Ret { val } => val.iter().copied().collect(),
        Op::Select {
            cond,
            true_val,
            false_val,
        } => vec![*cond, *true_val, *false_val],
        Op::Phi { incoming } => incoming.iter().map(|&(id, _)| id).collect(),
        Op::InsertValue { aggregate, value, .. } => vec![*aggregate, *value],
        Op::ExtractValue { aggregate, .. } => vec![*aggregate],
        Op::ExtractElement { vec, idx } => vec![*vec, *idx],
        Op::InsertElement { vec, elt, idx } => vec![*vec, *elt, *idx],
        Op::ShuffleVector { lhs, rhs, mask } => vec![*lhs, *rhs, *mask],
        Op::Call { args, .. } => args.clone(),
        Op::Unknown { .. } => vec![],
    }
}

impl Pointer {
    fn root(id: u32, space: AddressSpace, align: u32, read_only: bool) -> Self {
        Self {
            roots: BTreeSet::from([id]),
            space,
            offset: Some(0),
            alignment: factor(align.max(1).into()),
            read_only,
            nullable: false,
            component: None,
        }
    }

    fn merge(&mut self, other: &Self) {
        self.roots.extend(&other.roots);
        if self.space != other.space {
            self.space = AddressSpace::Device;
        }
        if self.offset != other.offset {
            self.offset = None;
        }
        if self.component != other.component {
            self.component = None;
        }
        self.alignment = self.alignment.min(other.alignment);
        self.read_only &= other.read_only;
        self.nullable |= other.nullable;
    }

    fn add(mut self, offset: Option<Offset>) -> Self {
        self.offset = self.offset.and_then(|v| v.checked_add(offset?.exact?));
        self.alignment = self.alignment.min(offset.map_or(1, |o| o.align));
        self.component = self
            .component
            .and_then(|i| i.checked_add(offset?.component?))
            .filter(|&i| i < 4);
        self
    }
}

fn int_align(k: &AirKernel, op: &Op, ty: &AirType, values: &[u32]) -> u32 {
    let a = |n: u32| values.get(n as usize).copied().unwrap_or(1);
    match *op {
        Op::BinOp {
            opcode, lhs, rhs, ..
        } => match opcode {
            0 | 1 | 11 | 12 => a(lhs).min(a(rhs)),
            2 => (a(lhs) * a(rhs)).min(16),
            7 => (a(lhs) << integer(k, rhs).unwrap_or(0).clamp(0, 4)).min(16),
            8 => (a(lhs) >> integer(k, rhs).unwrap_or(4).clamp(0, 4)).max(1),
            10 => a(lhs).max(a(rhs)),
            _ => 1,
        },
        Op::Cast { opcode: 0, src } => match ty {
            AirType::Int(bits) => a(src).min(1 << (*bits).min(4)),
            _ => 1,
        },
        Op::Cast {
            opcode: 1 | 2 | 9 | 11,
            src,
        } => a(src),
        Op::Select {
            true_val,
            false_val,
            ..
        } => a(true_val).min(a(false_val)),
        Op::Phi { ref incoming } => incoming.iter().map(|&(id, _)| a(id)).min().unwrap_or(1),
        _ => 1,
    }
}

enum Definition<'a> {
    Instruction(&'a Op),
    ConstantGep(u32, &'a AirType, &'a [u32]),
}

impl Provenance {
    fn seed(&mut self, id: u32, origin: Origin, ptr: Pointer) {
        if let Some(target) = self.pointers.get_mut(id as usize) {
            *target = Some(ptr);
            self.origins[id as usize] = Some(origin);
        }
    }

    fn derive(
        &self,
        k: &AirKernel,
        id: u32,
        def: &Definition<'_>,
        align: &[u32],
    ) -> Option<Pointer> {
        let ty = &k.values[id as usize].ty;
        let project = |base, elem: &AirType, indices: &[u32]| {
            Some(self.get(base)?.clone().add(gep(k, elem, indices, align)))
        };
        let op = match def {
            Definition::ConstantGep(ptr, elem, indices) => return project(*ptr, elem, indices),
            Definition::Instruction(op) => *op,
        };
        match op {
            Op::Gep {
                ptr,
                src_elem_ty,
                indices,
                ..
            } => project(*ptr, src_elem_ty, indices),
            Op::Cast {
                opcode: 11 | 12,
                src,
            } => {
                let mut p = self.get(*src)?.clone();
                if matches!(op, Op::Cast { opcode: 12, .. }) {
                    let (_, dest) = pointer_type(ty)?;
                    if dest != AddressSpace::Private {
                        p.space = dest;
                    }
                }
                Some(p)
            }
            Op::Cast { opcode: 10, src } => {
                let (_, mut space) = pointer_type(ty)?;
                if space == AddressSpace::Private {
                    space = AddressSpace::Device;
                }
                Some(Pointer::root(id, space, *align.get(*src as usize)?, false))
            }
            Op::Select { .. } | Op::Phi { .. } => {
                let mut result: Option<Pointer> = None;
                let mut nullable = false;
                for v in operands(op)
                    .into_iter()
                    .skip(usize::from(matches!(op, Op::Select { .. })))
                {
                    if matches!(
                        k.values.get(v as usize)?.constant,
                        Some(AirConstant::Null | AirConstant::Undef)
                    ) {
                        nullable = true;
                    } else if let Some(p) = self.get(v) {
                        if let Some(ref mut prev) = result {
                            prev.merge(p);
                        } else {
                            result = Some(p.clone());
                        }
                    }
                }
                let mut result = result?;
                result.nullable |= nullable;
                Some(result)
            }
            Op::ExtractValue { aggregate: src, .. }
            | Op::ExtractElement { vec: src, .. }
            | Op::Load { ptr: src, .. }
                if self.origin(*src) == Some(Origin::StageInput) =>
            {
                let mut p = self.get(*src)?.clone();
                if let Op::ExtractElement { idx, .. } = op {
                    p.component = p
                        .component
                        .and_then(|i| i.checked_add(u32::try_from(integer(k, *idx)?).ok()?))
                        .filter(|&c| c < 4);
                }
                Some(p)
            }
            _ => None,
        }
    }
}

/// Solve roots and alignments to a fixed point, including loop backedges.
/// Conflicting offsets widen to unknown. No pass limit or recursive SSA walk.
pub fn analyze(kernel: &AirKernel) -> Provenance {
    let n = kernel.values.len();
    let mut out = Provenance {
        pointers: vec![None; n],
        origins: vec![None; n],
        written: BTreeSet::new(),
        escaped: BTreeSet::new(),
        constant_buffers: Vec::new(),
    };
    let mut defs: Vec<_> = (0..n).map(|_| None).collect();
    let mut users = vec![Vec::new(); n];
    let mut align = vec![1; n];
    for (i, v) in kernel.values.iter().enumerate() {
        let id = i as u32;
        if let (Some(global), Some((elem, space))) = (&v.global, pointer_type(&v.ty)) {
            let (size, a) = layout(elem).unwrap_or((0, 1));
            let min = if space == AddressSpace::Threadgroup && size >= 16 {
                16
            } else {
                1
            };
            out.seed(
                id,
                Origin::Global,
                Pointer::root(
                    id,
                    space,
                    a.max(global.align).max(min),
                    space == AddressSpace::Constant,
                ),
            );
        } else if let Some(AirConstant::Gep {
            ptr,
            src_elem_ty,
            indices,
        }) = &v.constant
        {
            defs[i] = Some(Definition::ConstantGep(*ptr, src_elem_ty, indices));
            if let Some(u) = users.get_mut(*ptr as usize) {
                u.push(id);
            }
        } else if let Some(c) = integer(kernel, id) {
            align[i] = factor(c);
        }
    }
    for arg in &kernel.args {
        let id = arg.value_id;
        if let Some((resource, space)) = binding(arg) {
            let ro = space == AddressSpace::Constant
                || arg.access == AirAccess::Read
                || resource == Resource::Sampler;
            out.seed(
                id,
                Origin::Argument {
                    resource,
                    slot: arg.buffer_index,
                },
                Pointer::root(id, space, arg.type_align, ro),
            );
        } else if arg.kind == AirArgKind::FragmentPosition {
            let mut p = Pointer::root(id, AddressSpace::Private, 1, true);
            p.component = Some(0);
            out.seed(id, Origin::StageInput, p);
        }
    }
    for ins in kernel.blocks.iter().flat_map(|b| &b.instrs) {
        let Some(id) = ins.result_id.filter(|&id| (id as usize) < n) else {
            continue;
        };
        let i = id as usize;
        for v in operands(&ins.kind) {
            if let Some(u) = users.get_mut(v as usize) {
                u.push(id);
            }
        }
        if let Some((elem, space)) = pointer_type(&ins.result_ty) {
            match ins.kind {
                Op::Alloca { count, align } => {
                    let layout = layout(elem);
                    if layout.is_none() || !matches!(integer(kernel, count), Some(1..=4096)) {
                        out.escaped.insert(id);
                    }
                    let a = layout.map_or(1, |(_, a)| a).max(align).max(4);
                    out.seed(
                        id,
                        Origin::Alloca,
                        Pointer::root(id, AddressSpace::Private, a, false),
                    );
                    continue;
                }
                Op::Load { ptr, .. } => {
                    let inferred = resource_type(&ins.result_ty, space);
                    let resource = match inferred {
                        Resource::Texture | Resource::Sampler => inferred,
                        _ => match out.origin(ptr) {
                            Some(Origin::Argument { resource, .. }) => resource,
                            _ => inferred,
                        },
                    };
                    out.seed(
                        id,
                        Origin::Indirect {
                            address: ptr,
                            resource,
                        },
                        Pointer::root(id, space, 1, space == AddressSpace::Constant),
                    );
                    continue;
                }
                Op::Cast { opcode: 10, .. } => out.origins[i] = Some(Origin::Integer),
                _ => {}
            }
        }
        defs[i] = Some(Definition::Instruction(&ins.kind));
        align[i] = 16;
    }
    let mut work = VecDeque::new();
    let mut queued = vec![false; n];
    for i in 0..n {
        if defs[i].is_some() {
            work.push_back(i);
            queued[i] = true;
        }
        if let Some(p) = &out.pointers[i] {
            align[i] = p.alignment;
        }
    }
    while let Some(i) = work.pop_front() {
        queued[i] = false;
        let Some(def) = &defs[i] else { continue };
        let next = out.derive(kernel, i as u32, def, &align);
        let a = match (&next, def) {
            (Some(p), _) => p.alignment,
            (None, Definition::Instruction(op)) => {
                int_align(kernel, op, &kernel.values[i].ty, &align)
            }
            _ => 1,
        };
        if next == out.pointers[i] && a == align[i] {
            continue;
        }
        out.pointers[i] = next;
        align[i] = a;
        for &id in &users[i] {
            let j = id as usize;
            if !queued[j] {
                queued[j] = true;
                work.push_back(j);
            }
        }
    }
    out.effects(kernel);
    out
}

// Root cbuffer limits from nvair2nir.h. Only statically bounded, read-only
// loads are candidates. AirKernel does not expose helper bodies or noalias.
const MAX_CBUF_BYTES: u32 = 65536;

impl Provenance {
    fn effects(&mut self, k: &AirKernel) {
        let mut spans = vec![Some(0u32); k.values.len()];
        let mut used = vec![false; k.values.len()];
        for ins in k.blocks.iter().flat_map(|b| &b.instrs) {
            if !matches!(&ins.kind, Op::Call { callee_name, .. } if marker(callee_name)) {
                for id in operands(&ins.kind) {
                    if let Some(v) = used.get_mut(id as usize) {
                        *v = true;
                    }
                }
            }
        }
        for ins in k.blocks.iter().flat_map(|b| &b.instrs) {
            for (index, id) in operands(&ins.kind).into_iter().enumerate() {
                let Some(p) = self.pointers.get(id as usize).and_then(Option::as_ref) else {
                    continue;
                };
                let result = ins.result_id.and_then(|v| self.get(v));
                let mut write = false;
                let mut escape = false;
                let mut promote = true;
                let mut keep_bank = true;
                let mut end = None;
                match &ins.kind {
                    Op::Gep { indices, .. } if index == 0 => {
                        promote = indices.first().and_then(|&v| integer(k, v)) == Some(0);
                        keep_bank = result.is_some_and(|v| v.offset.is_some_and(|n| n >= 0));
                    }
                    Op::Cast {
                        opcode: 11 | 12, ..
                    } => {
                        promote = ins.result_id.and_then(|v| used.get(v as usize)) == Some(&false)
                            || matches!((pointer_type(&k.values[id as usize].ty),pointer_type(&ins.result_ty)),
                                (Some((src,_)),Some((dst,_))) if src==dst || *dst==AirType::Opaque);
                    }
                    Op::Phi { .. } | Op::Select { .. } => {
                        promote = false;
                        keep_bank = result.is_some_and(|v| v.roots.len() == 1 && !v.nullable);
                    }
                    Op::Load { volatile, .. } => {
                        promote = !*volatile;
                        end = p.offset.and_then(|o| u32::try_from(o).ok()).and_then(|o| {
                            let (size, _) = layout(&ins.result_ty)?;
                            (size > 0).then_some(o)?.checked_add(size)
                        });
                        keep_bank = !*volatile
                            && !p.nullable
                            && p.roots.len() == 1
                            && end.is_some_and(|n| n <= MAX_CBUF_BYTES)
                            && !matches!(ins.result_ty, AirType::Vector { len: 5.., .. });
                    }
                    Op::Store { volatile, .. } if index == 0 => {
                        write = true;
                        promote = !*volatile;
                        keep_bank = false;
                    }
                    Op::Call { callee_name, .. } if marker(callee_name) => {}
                    Op::Call { callee_name, .. } => {
                        promote = false;
                        keep_bank = false;
                        let name = callee_name.as_str();
                        if name.starts_with("air.atomic.") {
                            write = (index == 0 && !name.contains(".load."))
                                || (index == 1 && name.contains(".cmpxchg."));
                        } else if name.starts_with("air.store.")
                            || name.starts_with("air.simdgroup_matrix_8x8_store")
                        {
                            write = index == 1;
                        } else if [
                            "llvm.memcpy.",
                            "llvm.memmove.",
                            "llvm.memset.",
                            "air.write_texture_",
                        ]
                        .iter()
                        .any(|p| name.starts_with(p))
                        {
                            write = index == 0;
                        } else {
                            escape = !readonly_call(name);
                        }
                    }
                    Op::ICmp { .. } => {
                        promote = false;
                        keep_bank = false;
                    }
                    _ => {
                        escape = true;
                        keep_bank = false;
                    }
                }
                for &root in &p.roots {
                    if write {
                        self.written.insert(root);
                    }
                    if escape || (!promote && self.origins[root as usize] == Some(Origin::Alloca)) {
                        self.escaped.insert(root);
                    }
                    let span = &mut spans[root as usize];
                    if !keep_bank {
                        *span = None;
                    } else if let (Some(old), Some(end)) = (span, end) {
                        *old = (*old).max(end);
                    }
                }
            }
        }
        for p in self.pointers.iter_mut().flatten() {
            if !p.roots.is_disjoint(&self.written) || !p.roots.is_disjoint(&self.escaped) {
                p.read_only = false;
            }
        }
        let mut slots = BTreeSet::new();
        for arg in &k.args {
            if self.constant_buffers.len() == 7 {
                break;
            }
            if binding(arg) != Some((Resource::Buffer, AddressSpace::Constant))
                || arg.buffer_index >= 31
                || !slots.insert(arg.buffer_index)
                || !self.get(arg.value_id).is_some_and(|p| p.read_only)
            {
                continue;
            }
            if let Some(Some(bytes @ 1..)) = spans.get(arg.value_id as usize).copied() {
                self.constant_buffers.push(ConstantBuffer {
                    root: arg.value_id,
                    slot: arg.buffer_index,
                    bank: self.constant_buffers.len() as u8 + 1,
                    bytes,
                });
            }
        }
    }
}

pub(crate) fn marker(name: &str) -> bool {
    ["llvm.lifetime.", "llvm.dbg.", "llvm.invariant."]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

fn readonly_call(name: &str) -> bool {
    [
        "air.read_texture_",
        "air.read_depth_",
        "air.sample_",
        "air.gather_",
        "air.get_",
        "air.calculate_",
        "air.compute_lod_",
        "air.is_null_texture",
        "air.simdgroup_matrix_8x8_load",
        "air.simdgroup_matrix_8x8_multiply",
        "air.load.",
        "llvm.assume",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
}
#[cfg(test)]
mod tests {
    use super::*;
    fn value(ty: AirType) -> crate::ir::AirValue {
        crate::ir::AirValue::ssa(ty)
    }
    fn k(
        args: Vec<AirArg>,
        values: Vec<crate::ir::AirValue>,
        instrs: Vec<crate::ir::AirInstr>,
    ) -> AirKernel {
        AirKernel {
            name: "t".into(),
            stage: 0,
            output_kind: 0,
            func_value_id: 0,
            args,
            blocks: vec![crate::ir::AirBlock { id: 0, instrs }],
            values,
            mesh_info: None,
        }
    }
    fn arg(id: u32, kind: AirArgKind, space: u32, access: AirAccess) -> AirArg {
        AirArg {
            arg_index: id,
            value_id: id,
            kind,
            buffer_index: id,
            address_space: space,
            access,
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
    #[test]
    fn gep_preserves_space_and_offset() {
        let a = arg(0, AirArgKind::Buffer, 1, AirAccess::Read);
        let mut vals = vec![
            value(a.ty.clone()),
            value(AirType::Int(32)),
            value(AirType::Pointer {
                pointee: Box::new(AirType::Int(32)),
                addr_space: 1,
            }),
        ];
        vals[1].constant = Some(AirConstant::Int(3));
        let i = crate::ir::AirInstr {
            result_id: Some(2),
            result_ty: vals[2].ty.clone(),
            kind: Op::Gep {
                inbounds: true,
                src_elem_ty: AirType::Int(32),
                ptr: 0,
                indices: vec![1],
            },
        };
        let p = analyze(&k(vec![a], vals, vec![i]));
        assert_eq!(p.get(2).unwrap().space, AddressSpace::Device);
        assert_eq!(p.get(2).unwrap().offset, Some(12));
    }
    #[test]
    fn phi_widens_space_and_offset() {
        let a = arg(0, AirArgKind::Buffer, 1, AirAccess::Read);
        let b = arg(1, AirArgKind::Buffer, 2, AirAccess::Read);
        let ty = a.ty.clone();
        let vals = vec![
            value(ty.clone()),
            value(b.ty.clone()),
            value(ty.clone()),
            value(AirType::Int(1)),
        ];
        let i = crate::ir::AirInstr {
            result_id: Some(2),
            result_ty: ty,
            kind: Op::Phi {
                incoming: vec![(0, 0), (1, 1)],
            },
        };
        let p = analyze(&k(vec![a, b], vals, vec![i]));
        assert_eq!(p.get(2).unwrap().space, AddressSpace::Device);
        assert_eq!(p.origin(2), None);
    }
    #[test]
    fn store_clears_readonly() {
        let a = arg(0, AirArgKind::Buffer, 1, AirAccess::Read);
        let vals = vec![value(a.ty.clone()), value(AirType::Int(32))];
        let i = crate::ir::AirInstr {
            result_id: None,
            result_ty: AirType::Void,
            kind: Op::Store {
                ptr: 0,
                val: 1,
                align: 4,
                volatile: false,
            },
        };
        assert!(
            !analyze(&k(vec![a], vals, vec![i]))
                .get(0)
                .unwrap()
                .read_only
        );
    }
    #[test]
    fn alloca_is_private() {
        let vals = vec![
            value(AirType::Int(32)),
            value(AirType::Pointer {
                pointee: Box::new(AirType::Int(32)),
                addr_space: 0,
            }),
        ];
        let i = crate::ir::AirInstr {
            result_id: Some(1),
            result_ty: vals[1].ty.clone(),
            kind: Op::Alloca { count: 0, align: 4 },
        };
        assert_eq!(
            analyze(&k(vec![], vals, vec![i])).get(1).unwrap().space,
            AddressSpace::Private
        );
    }
    fn ins(id: u32, ty: &AirType, kind: Op) -> crate::ir::AirInstr {
        crate::ir::AirInstr {
            result_id: Some(id),
            result_ty: ty.clone(),
            kind,
        }
    }
    fn constant(n: i64) -> crate::ir::AirValue {
        let mut v = value(AirType::Int(32));
        v.constant = Some(AirConstant::Int(n));
        v
    }
    fn void(kind: Op) -> crate::ir::AirInstr {
        crate::ir::AirInstr {
            result_id: None,
            result_ty: AirType::Void,
            kind,
        }
    }
    fn projection(ptr: u32, index: u32) -> Op {
        Op::Gep {
            ptr,
            indices: vec![index],
            src_elem_ty: AirType::Int(32),
            inbounds: true,
        }
    }
    #[test]
    fn loop_widens_offset_without_losing_root() {
        let mut a = arg(0, AirArgKind::Buffer, 2, AirAccess::Read);
        a.type_align = 16;
        let ty = a.ty.clone();
        let kernel = k(
            vec![a],
            vec![
                value(ty.clone()),
                constant(1),
                value(ty.clone()),
                value(ty.clone()),
            ],
            vec![
                ins(
                    2,
                    &ty,
                    Op::Phi {
                        incoming: vec![(0, 0), (3, 1)],
                    },
                ),
                ins(3, &ty, projection(2, 1)),
            ],
        );
        let p = analyze(&kernel);
        for id in [2, 3] {
            let v = p.get(id).unwrap();
            assert_eq!((v.offset, v.alignment, v.read_only), (None, 4, true));
            assert_eq!(p.origin(id), p.origin(0));
        }
    }

    #[test]
    fn casts_select_and_memcpy_write_only_the_destination_roots() {
        let a = arg(0, AirArgKind::Buffer, 1, AirAccess::Read);
        let b = arg(1, AirArgKind::Buffer, 3, AirAccess::Read);
        let ty = a.ty.clone();
        let mut vals = vec![value(ty.clone()); 7];
        vals[1].ty = b.ty.clone();
        vals[2] = constant(1);
        vals[3].constant = Some(AirConstant::Null);
        let p = analyze(&k(
            vec![a, b],
            vals,
            vec![
                ins(4, &ty, Op::Cast { opcode: 12, src: 1 }),
                ins(5, &ty, Op::Cast { opcode: 11, src: 4 }),
                ins(
                    6,
                    &ty,
                    Op::Select {
                        cond: 2,
                        true_val: 5,
                        false_val: 3,
                    },
                ),
                void(Op::Call {
                    callee_name: "llvm.memcpy.p1.p1.i64".into(),
                    args: vec![6, 0, 2],
                    flags: 0,
                }),
            ],
        ));
        assert_eq!(p.written, BTreeSet::from([1]));
        assert!(p.get(0).unwrap().read_only);
        assert_eq!(p.get(1).unwrap().space, AddressSpace::Threadgroup);
        assert_eq!(p.get(6).unwrap().space, AddressSpace::Device);
        assert!(p.get(6).unwrap().nullable);
        assert!(!p.get(5).unwrap().read_only);
    }

    #[test]
    fn indirect_texture_keeps_descriptor_address() {
        let a = arg(0, AirArgKind::Buffer, 2, AirAccess::Read);
        let ty = AirType::Pointer {
            addr_space: 1,
            pointee: Box::new(AirType::Struct {
                name: Some("air.texture_2d".into()),
                fields: vec![],
                packed: false,
            }),
        };
        let vals = vec![value(a.ty.clone()), value(ty.clone())];
        let p = analyze(&k(
            vec![a],
            vals,
            vec![
                ins(
                    1,
                    &ty,
                    Op::Load {
                        ptr: 0,
                        align: 8,
                        volatile: false,
                    },
                ),
                void(Op::Call {
                    callee_name: "air.write_texture_2d.v4f32".into(),
                    args: vec![1],
                    flags: 0,
                }),
            ],
        ));
        assert_eq!(
            p.origin(1),
            Some(Origin::Indirect {
                address: 0,
                resource: Resource::Texture
            })
        );
        assert!(p.get(0).unwrap().read_only);
        assert_eq!(p.written, BTreeSet::from([1]));
        assert_eq!(p.constant_buffers[0].bytes, 8);
    }

    #[test]
    fn padded_and_packed_geps_use_storage_layout() {
        for (packed, offset) in [(true, 1), (false, 16)] {
            let ty = AirType::Struct {
                name: None,
                packed,
                fields: vec![
                    AirType::Int(8),
                    AirType::Vector {
                        elem: Box::new(AirType::Float),
                        len: 3,
                    },
                ],
            };
            let a = arg(0, AirArgKind::Buffer, 2, AirAccess::Read);
            let mut derived = value(a.ty.clone());
            derived.constant = Some(AirConstant::Gep {
                ptr: 0,
                src_elem_ty: ty,
                indices: vec![1, 2],
            });
            let vals = vec![value(a.ty.clone()), constant(0), constant(1), derived];
            let p = analyze(&k(vec![a], vals, vec![]));
            assert_eq!(p.get(3).unwrap().offset, Some(offset));
        }
    }

    #[test]
    fn cbuf_requires_proven_load_span() {
        let a = arg(0, AirArgKind::Buffer, 2, AirAccess::Read);
        let ty = a.ty.clone();
        let mut kernel = k(
            vec![a],
            vec![
                value(ty.clone()),
                constant(16383),
                value(ty.clone()),
                value(AirType::Int(32)),
            ],
            vec![
                ins(2, &ty, projection(0, 1)),
                ins(
                    3,
                    &AirType::Int(32),
                    Op::Load {
                        ptr: 2,
                        align: 4,
                        volatile: false,
                    },
                ),
            ],
        );
        assert_eq!(analyze(&kernel).constant_buffers[0].bytes, 65536);
        for idx in [Some(16384), Some(-1), None] {
            kernel.values[1].constant = idx.map(AirConstant::Int);
            assert!(analyze(&kernel).constant_buffers.is_empty());
        }
    }

    #[test]
    fn lifetime_markers_do_not_escape_but_unknown_calls_do() {
        let ty = arg(0, AirArgKind::Buffer, 0, AirAccess::Unknown).ty;
        let mut kernel = k(
            vec![],
            vec![constant(1), value(ty.clone())],
            vec![
                ins(1, &ty, Op::Alloca { count: 0, align: 8 }),
                void(Op::Call {
                    callee_name: "llvm.lifetime.start.p0".into(),
                    args: vec![0, 1],
                    flags: 0,
                }),
            ],
        );
        assert!(analyze(&kernel).promotable_alloca(1));
        kernel.blocks[0].instrs.push(void(Op::Call {
            callee_name: "external".into(),
            args: vec![1],
            flags: 0,
        }));
        assert!(!analyze(&kernel).promotable_alloca(1));
    }

    #[test]
    fn integer_alignment_and_stage_components() {
        let mut a = arg(0, AirArgKind::FragmentPosition, 0, AirAccess::Read);
        a.ty = AirType::Vector {
            elem: Box::new(AirType::Float),
            len: 4,
        };
        let ptr = arg(0, AirArgKind::Buffer, 1, AirAccess::Read).ty;
        let vals = vec![
            value(a.ty.clone()),
            constant(2),
            value(AirType::Float),
            value(AirType::Int(32)),
            value(ptr.clone()),
        ];
        let p = analyze(&k(
            vec![a],
            vals,
            vec![
                ins(2, &AirType::Float, Op::ExtractElement { vec: 0, idx: 1 }),
                ins(
                    3,
                    &AirType::Int(32),
                    Op::BinOp {
                        opcode: 7,
                        lhs: 1,
                        rhs: 1,
                        flags: 0,
                    },
                ),
                ins(4, &ptr, Op::Cast { opcode: 10, src: 3 }),
            ],
        ));
        assert_eq!(p.get(2).unwrap().component, Some(2));
        assert_eq!(p.get(4).unwrap().alignment, 8);
        assert_eq!(p.origin(4), Some(Origin::Integer));
    }
}
