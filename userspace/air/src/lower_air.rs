// SPDX-License-Identifier: MIT
//! Emit the structured plan from cfg.rs. Multi-block SSA values use function
//! locals so Mesa can restore dominance and build loop PHIs in nir_lower_vars_to_ssa.
use crate::{
    builtins,
    cfg::{Node, Plan, Test},
    ir::{AirConstant as Const, AirInstr, AirInstrKind as Op, AirKernel, AirType as Ty},
    lower_compute as compute, lower_graphics as graphics, lower_texture,
    metadata::{AirEntryPoint, ArgSemantic as A},
    nir_ffi::*,
    preflight,
    provenance::{self, integer, layout},
};

pub(crate) type Result<T> = std::result::Result<T, String>;
#[derive(Default)]
pub(crate) struct Bindings {
    pub buffers: u32,
    pub vertex_attributes: u32,
    pub float_attributes: u32,
    pub sampled: bool,
    pub shared: u32,
    pub scratch: u32,
}

// The bridge uses offsets for scratch/shared memory and 64-bit GPU virtual
// addresses for device and constant buffers (nvd_nir_shim.c memory helpers).
pub(crate) fn shape(ty: &Ty) -> Result<(u32, u32)> {
    match ty {
        Ty::Pointer {
            addr_space: 0 | 3, ..
        } => Ok((32, 1)),
        Ty::Pointer {
            addr_space: 1 | 2, ..
        } => Ok((64, 1)),
        _ => preflight::shape(ty)
            .filter(|&(_, c)| c <= 4)
            .ok_or_else(|| format!("unsupported NIR value {}", ty.format_ir())),
    }
}

fn fields(ty: &Ty) -> &[Ty] {
    match ty {
        Ty::Struct { fields, .. } => fields,
        other => std::slice::from_ref(other),
    }
}

pub(crate) fn alu<'id>(
    b: &mut NirBuilder<'id>,
    op: &str,
    args: &[NirDef<'id>],
) -> Result<NirDef<'id>> {
    b.alu(op, args)
        .ok_or_else(|| format!("invalid NIR operation {op}"))
}

type Value<'id> = Vec<NirDef<'id>>;
struct Emitter<'a, 'id> {
    b: &'a mut NirBuilder<'id>,
    k: &'a AirKernel,
    ep: &'a AirEntryPoint,
    bindings: Bindings,
    defs: Vec<Value<'id>>,
    locals: Vec<Vec<NirVar<'id>>>,
    shared_offsets: std::collections::HashMap<u32, u32>,
    cbuf_table_ptrs: std::collections::HashSet<u32>,
    pc: Option<NirVar<'id>>,
    freeze_undef: bool,
}

pub(crate) fn emit<'id>(
    b: &mut NirBuilder<'id>,
    k: &AirKernel,
    ep: &AirEntryPoint,
    plan: &Plan,
    lengths: &[u32],
) -> Result<Bindings> {
    let pc = plan.fallback.map(|_| b.local("pc", Scalar::Uint, 32, 1, 0));
    let mut e = Emitter {
        b,
        k,
        ep,
        shared_offsets: Default::default(),
        cbuf_table_ptrs: Default::default(),
        bindings: Bindings::default(),
        defs: vec![vec![]; k.values.len()],
        locals: vec![vec![]; k.values.len()],
        pc,
        // LLVM LangRef, freeze: NIR undef can vary per use. Pick zero at
        // the source, including undef lanes reaching freeze via a PHI.
        freeze_undef: k
            .blocks
            .iter()
            .flat_map(|bb| &bb.instrs)
            .any(|i| matches!(i.kind, Op::Freeze { .. })),
    };
    e.inputs(lengths)?;
    e.propagate_cbuf_tables();
    if k.blocks.len() > 1 {
        for i in k.blocks.iter().flat_map(|bb| &bb.instrs) {
            let Some(id) = i.result_id else { continue };
            for field in fields(&i.result_ty) {
                let (bits, c) = shape(field)?;
                let kind = if bits == 1 {
                    Scalar::Bool
                } else {
                    Scalar::Uint
                };
                e.locals[id as usize].push(e.b.local("air", kind, bits, c, 0));
            }
        }
    }
    e.region(&plan.body)?;
    Ok(e.bindings)
}

impl<'a, 'id> Emitter<'a, 'id> {
    fn propagate_cbuf_tables(&mut self) {
        if self.cbuf_table_ptrs.is_empty() {
            return;
        }
        loop {
            let before = self.cbuf_table_ptrs.len();
            for bb in &self.k.blocks {
                for ins in &bb.instrs {
                    let Some(res) = ins.result_id else {
                        continue;
                    };
                    let derived = match &ins.kind {
                        Op::Gep { ptr, .. } => self.cbuf_table_ptrs.contains(ptr),
                        Op::Cast { opcode: 11, src } => self.cbuf_table_ptrs.contains(src),
                        Op::Select {
                            true_val,
                            false_val,
                            ..
                        } => {
                            self.cbuf_table_ptrs.contains(true_val)
                                || self.cbuf_table_ptrs.contains(false_val)
                        }
                        Op::Phi { incoming } => {
                            incoming.iter().any(|(v, _)| self.cbuf_table_ptrs.contains(v))
                        }
                        _ => false,
                    };
                    if derived {
                        self.cbuf_table_ptrs.insert(res);
                    }
                }
            }
            if self.cbuf_table_ptrs.len() == before {
                break;
            }
        }
    }

    fn inputs(&mut self, lengths: &[u32]) -> Result<()> {
        let tg_arg_count = self
            .ep
            .args
            .iter()
            .filter(|d| d.semantic == A::Threadgroup)
            .count();
        let has_shared_global = self
            .k
            .blocks
            .iter()
            .flat_map(|bb| &bb.instrs)
            .flat_map(|i| provenance::operands(&i.kind))
            .any(|id| {
                self.k.values.get(id as usize).is_some_and(|v| {
                    v.global.is_some()
                        && matches!(v.ty, Ty::Pointer { addr_space: 3, .. })
                })
            });
        for desc in &self.ep.args {
            let a = &desc.arg;
            let id = a.value_id as usize;
            if self.k.values.get(id).is_none_or(|v| v.ty != a.ty) {
                return Err("AIR reflection argument mismatch".into());
            }
            let slot = a.buffer_index;
            let v = match desc.semantic {
                A::StageInput if self.b.stage() == Stage::Vertex => graphics::vertex_input(
                    self.b,
                    desc,
                    &mut self.bindings.vertex_attributes,
                    &mut self.bindings.float_attributes,
                )?,
                A::Texture | A::Sampler => {
                    // Keep AIR's 64-bit opaque pointer width until a NIR resource use.
                    let h = lower_texture::handle(desc)?;
                    self.b.imm_raw(64, &[h.into()])
                }
                A::Buffer
                    if slot < 32
                        && matches!(
                            a.ty,
                            Ty::Pointer {
                                addr_space: 1 | 2,
                                ..
                            }
                        ) =>
                {
                    self.bindings.buffers |= 1 << slot;
                    self.b.load_buffer_addr(slot)
                }
                // Metal array_ref<device/constant T*> [[buffer(slot)]]: AIR encodes
                // it as an addrspace(0) pointer to an array of 64-bit device/constant
                // pointers backed by consecutive cb0[slot * 8] entries.
                A::Buffer
                    if slot < 32
                        && matches!(
                            &a.ty,
                            Ty::Pointer {
                                pointee,
                                addr_space: 0,
                            } if matches!(
                                pointee.as_ref(),
                                Ty::Pointer {
                                    addr_space: 1 | 2,
                                    ..
                                }
                            )
                        ) =>
                {
                    self.bindings.buffers |= 1 << slot;
                    self.cbuf_table_ptrs.insert(a.value_id);
                    self.b.imm_uint(slot * 8)
                }
                A::Threadgroup if self.b.stage() == Stage::Compute => {
                    let Ty::Pointer {
                        pointee,
                        addr_space: 3,
                    } = &a.ty
                    else {
                        return Err("invalid threadgroup pointer".into());
                    };
                    if lengths.iter().all(|&n| n == 0) && tg_arg_count == 1 && !has_shared_global {
                        // Single dynamic [[threadgroup(N)]] slot with no static shared
                        // globals starts at offset 0; runtime dispatch supplies its byte size.
                        self.b.imm_uint(0)
                    } else {
                        let len = lengths
                            .get(slot as usize)
                            .copied()
                            .filter(|&n| n != 0)
                            .ok_or_else(|| {
                                format!("missing byte length for [[threadgroup({slot})]]")
                            })?;
                        let align = if a.type_align != 0 {
                            a.type_align
                        } else {
                            layout(pointee).ok_or("unknown threadgroup alignment")?.1
                        };
                        let base = compute::allocate(&mut self.bindings.shared, len, align)?;
                        self.b.imm_uint(base)
                    }
                }
                sem => {
                    let (bits, c) = shape(&a.ty)?;
                    let mut v = if self.b.stage() == Stage::Compute {
                        compute::system_value(self.b, sem)?
                    } else {
                        graphics::input(self.b, desc)?
                    };
                    if c > v.components() {
                        return Err(format!("invalid system value width for {sem:?}"));
                    }
                    if v.components() != c {
                        v = self.b.resize(v, c, 0)
                    }
                    if v.bits() != bits {
                        if a.ty.is_float_or_float_vec() || bits == 1 {
                            return Err("unsupported system value type".into());
                        }
                        let from = if v.bits() == 1 {
                            Scalar::Bool
                        } else {
                            Scalar::Uint
                        };
                        v = self.b.convert(v, from, Scalar::Uint, bits);
                    }
                    v
                }
            };
            self.defs[id] = vec![v];
        }
        Ok(())
    }

    fn set(&mut self, id: u32, values: Value<'id>) -> Result<()> {
        let index = id as usize;
        let types = fields(&self.k.values[index].ty);
        if types.len() != values.len() {
            return Err(format!("invalid aggregate %{id}"));
        }
        for (i, (&v, ty)) in values.iter().zip(types).enumerate() {
            if shape(ty)? != (v.bits(), v.components()) {
                return Err(format!("shape mismatch for %{id} field {i}"));
            }
            if let Some(&var) = self.locals[index].get(i) {
                self.b.store_var(var, None, v, (1 << v.components()) - 1);
            }
        }
        if self.locals[index].is_empty() {
            self.defs[index] = values
        }
        Ok(())
    }

    fn get(&mut self, id: u32) -> Result<NirDef<'id>> {
        let values = self.value(id, 0)?;
        match values.as_slice() {
            [v] => Ok(*v),
            _ => Err(format!("expected a scalar or vector at %{id}")),
        }
    }

    fn value(&mut self, id: u32, depth: usize) -> Result<Value<'id>> {
        if depth > 32 {
            return Err("AIR constant nesting limit".into());
        }
        let index = id as usize;
        let v = self.k.values.get(index).ok_or("missing AIR value")?;
        if !self.defs[index].is_empty() {
            return Ok(self.defs[index].clone());
        }
        if !self.locals[index].is_empty() {
            return Ok(self.locals[index]
                .iter()
                .map(|&var| self.b.load_var(var, None))
                .collect());
        }
        if let (
            Some(g),
            Ty::Pointer {
                addr_space: 3,
                pointee,
            },
        ) = (&v.global, &v.ty)
        {
            if let Some(&base) = self.shared_offsets.get(&id) {
                return Ok(vec![self.b.imm_uint(base)]);
            }
            let init = g.initializer.and_then(|i| self.k.values.get(i as usize));
            if self.b.stage() != Stage::Compute
                || !matches!(init.and_then(|x| x.constant.as_ref()), Some(Const::Undef))
            {
                return Err("unsupported shared global initializer".into());
            }
            let (size, a) = layout(pointee).ok_or("unsized global")?;
            let base = compute::allocate(&mut self.bindings.shared, size, a.max(g.align))?;
            // Cache the offset, not a definition local to a conditional branch.
            self.shared_offsets.insert(id, base);
            return Ok(vec![self.b.imm_uint(base)]);
        }
        let constant = v
            .constant
            .as_ref()
            .ok_or_else(|| format!("unresolved AIR value %{id}"))?;
        if let Const::Gep {
            src_elem_ty,
            ptr,
            indices,
        } = constant
        {
            let [base] = self.value(*ptr, depth + 1)?[..] else {
                return Err("invalid constant pointer".into());
            };
            if indices.iter().any(|&n| integer(self.k, n).is_none()) {
                return Err("nonconstant GEP index".into());
            }
            return Ok(vec![self.gep(base, src_elem_ty, indices)?]);
        }
        if let Const::Aggregate(ids) = constant {
            let mut parts = Vec::new();
            for &child in ids {
                let [part] = self.value(child, depth + 1)?[..] else {
                    return Err("nested AIR aggregate".into());
                };
                parts.push(part);
            }
            if matches!(v.ty, Ty::Struct { .. }) {
                if fields(&v.ty).len() != parts.len() {
                    return Err("invalid constant struct".into());
                }
                return Ok(parts);
            }
            let (bits, c) = shape(&v.ty)?;
            if parts.len() != c as usize
                || parts
                    .iter()
                    .any(|x| x.bits() != bits || x.components() != 1)
            {
                return Err("invalid constant vector".into());
            }
            return Ok(vec![self.b.vector(&parts)]);
        }
        fields(&v.ty)
            .iter()
            .map(|field| {
                let (bits, c) = shape(field)?;
                Ok(match constant {
                    Const::Null => self.b.zero(c, bits),
                    Const::Undef if self.freeze_undef => self.b.zero(c, bits),
                    Const::Undef => self.b.undef(c, bits),
                    Const::Data(data) if data.len() == c as usize => self.b.imm_raw(bits, data),
                    other if c == 1 => self
                        .b
                        .imm_raw(bits, &[other.scalar_bits().ok_or("invalid AIR scalar")?]),
                    _ => return Err(format!("unsupported constant %{id}")),
                })
            })
            .collect()
    }

    // Match provenance.rs::gep, including padding before a struct member.
    fn gep(&mut self, mut addr: NirDef<'id>, mut ty: &Ty, indices: &[u32]) -> Result<NirDef<'id>> {
        let bits = addr.bits();
        if addr.components() != 1 || !matches!(bits, 32 | 64) {
            return Err("invalid GEP pointer".into());
        }
        for (pos, &idx) in indices.iter().enumerate() {
            if pos != 0 {
                match ty {
                    Ty::Struct { fields, packed, .. } => {
                        let i = integer(self.k, idx)
                            .and_then(|v| usize::try_from(v).ok())
                            .ok_or("dynamic struct index")?;
                        ty = fields.get(i).ok_or("invalid struct index")?;
                        let (end, _) = provenance::field_prefix(&fields[..i], *packed)
                            .ok_or("unsized struct")?;
                        let align = if *packed {
                            1
                        } else {
                            layout(ty).ok_or("unsized field")?.1
                        };
                        let offset = end
                            .checked_next_multiple_of(align)
                            .ok_or("struct overflow")?;
                        let delta = self.b.imm_raw(bits, &[offset.into()]);
                        addr = alu(self.b, "iadd", &[addr, delta])?;
                        continue;
                    }
                    Ty::Array { elem, .. } | Ty::Vector { elem, .. } => ty = elem,
                    _ => return Err("invalid GEP type".into()),
                }
            }
            let stride = layout(ty).ok_or("unknown GEP stride")?.0;
            let mut i = self.get(idx)?;
            if i.components() != 1 || i.bits() == 1 {
                return Err("invalid GEP index".into());
            }
            if i.bits() != bits {
                i = self.b.convert(i, Scalar::Int, Scalar::Int, bits)
            }
            let scale = self.b.imm_raw(bits, &[stride.into()]);
            let delta = alu(self.b, "imul", &[i, scale])?;
            addr = alu(self.b, "iadd", &[addr, delta])?;
        }
        Ok(addr)
    }

    fn region(&mut self, nodes: &[Node]) -> Result<()> {
        for node in nodes {
            match node {
                Node::Block(bb) => {
                    for (n, i) in self.k.blocks[*bb].instrs.iter().enumerate() {
                        self.instruction(i, *bb)
                            .map_err(|e| format!("bb{bb} instruction {n}: {e}"))?;
                    }
                }
                Node::Edge { copies, .. } => {
                    // PHI copies are simultaneous, including loop-carried swaps.
                    let mut pending = Vec::new();
                    for copy in copies {
                        pending.push((copy.dst, self.value(copy.src, 0)?))
                    }
                    for (id, v) in pending {
                        self.set(id, v)?
                    }
                }
                Node::If {
                    test,
                    then_body,
                    else_body,
                } => {
                    let cond = match *test {
                        Test::Value(id) => self.get(id)?,
                        Test::PcAtLeast(n) => {
                            let pc = self.b.load_var(self.pc.ok_or("missing dispatch pc")?, None);
                            let n = self.b.imm_uint(n as u32);
                            alu(self.b, "uge", &[pc, n])?
                        }
                        Test::Equal(id, n) | Test::UnsignedAtLeast(id, n) => {
                            let v = self.get(id)?;
                            let n = self.b.imm_raw(v.bits(), &[n]);
                            alu(
                                self.b,
                                if matches!(test, Test::Equal(..)) {
                                    "ieq"
                                } else {
                                    "uge"
                                },
                                &[v, n],
                            )?
                        }
                    };
                    self.b.push_if(cond);
                    self.region(then_body)?;
                    if !else_body.is_empty() {
                        self.b.push_else();
                        self.region(else_body)?
                    }
                    self.b.pop_if();
                }
                Node::Loop { body, .. } => {
                    self.b.push_loop();
                    self.region(body)?;
                    self.b.pop_loop()
                }
                Node::Continue => self.b.jump(Jump::Continue),
                Node::Break => self.b.jump(Jump::Break),
                Node::SetPc(n) => {
                    let n = self.b.imm_uint(*n as u32);
                    self.b
                        .store_var(self.pc.ok_or("missing dispatch pc")?, None, n, 1)
                }
                Node::Return(value) => {
                    match (self.b.stage(), value) {
                        (Stage::Compute, None) => (),
                        (Stage::Vertex | Stage::Fragment, Some(id)) => {
                            let v = self.value(*id, 0)?;
                            graphics::outputs(
                                self.b,
                                self.ep,
                                &self.k.values[*id as usize].ty,
                                &v,
                            )?;
                        }
                        _ => return Err("invalid AIR return".into()),
                    }
                    self.b.jump(Jump::Return);
                }
                // LLVM unreachable has no successor. End this path without
                // inventing a graphics result or continuing the dispatch loop.
                Node::Unreachable => self.b.jump(Jump::Return),
            }
        }
        Ok(())
    }

    fn index(&mut self, id: u32) -> Result<NirDef<'id>> {
        let x = self.get(id)?;
        if x.components() != 1 || x.bits() == 1 {
            return Err("invalid vector index".into());
        }
        Ok(if x.bits() == 32 {
            x
        } else {
            self.b.convert(x, Scalar::Uint, Scalar::Uint, 32)
        })
    }

    fn instruction(&mut self, i: &AirInstr, bb: usize) -> Result<()> {
        let ty = &i.result_ty;
        let id = || i.result_id.ok_or("missing AIR instruction result");
        let v = match &i.kind {
            Op::Br { .. }
            | Op::Switch { .. }
            | Op::Unreachable
            | Op::Ret { .. }
            | Op::Phi { .. } => return Ok(()),
            Op::FNeg { src, .. } => {
                let x = self.get(*src)?;
                alu(self.b, "fneg", &[x])?
            }
            Op::Freeze { src } => self.get(*src)?,
            Op::Unknown { .. } => return Err("unknown AIR opcode".into()),
            Op::BinOp {
                opcode, lhs, rhs, ..
            } => {
                let x = self.get(*lhs)?;
                let mut y = self.get(*rhs)?;
                // LLVM bitcode operation numbers in include/nvd_air.h.
                let op = if ty.is_float_or_float_vec() {
                    match opcode {
                        0 => "fadd",
                        1 => "fsub",
                        2 => "fmul",
                        4 => "fdiv",
                        6 => "frem",
                        _ => return Err("invalid floating operation".into()),
                    }
                } else {
                    if matches!(opcode, 7..=9) && y.bits() != 32 && y.bits() != 1 {
                        y = self.b.convert(y, Scalar::Uint, Scalar::Uint, 32)
                    }
                    [
                        "iadd", "isub", "imul", "udiv", "idiv", "umod", "irem", "ishl", "ushr",
                        "ishr", "iand", "ior", "ixor",
                    ][*opcode as usize]
                };
                alu(self.b, op, &[x, y])?
            }
            Op::Cast { opcode, src } => {
                let x = self.get(*src)?;
                cast(self.b, *opcode, x, ty, &self.k.values[*src as usize].ty)?
            }
            Op::ICmp { pred, lhs, rhs } | Op::FCmp { pred, lhs, rhs } => {
                let x = self.get(*lhs)?;
                let y = self.get(*rhs)?;
                compare(self.b, *pred, x, y)?
            }
            Op::Select {
                cond,
                true_val,
                false_val,
            } => {
                let c = self.get(*cond)?;
                let x = self.get(*true_val)?;
                let y = self.get(*false_val)?;
                alu(self.b, "bcsel", &[c, x, y])?
            }
            Op::Alloca { count, align } => {
                let Ty::Pointer {
                    pointee,
                    addr_space: 0,
                } = ty
                else {
                    return Err("non-private alloca".into());
                };
                if bb != 0 {
                    return Err("non-static alloca".into());
                }
                let (size, a) = layout(pointee).ok_or("unsized alloca")?;
                let bytes = integer(self.k, *count)
                    .and_then(|n| u32::try_from(n).ok())
                    .and_then(|n| size.checked_mul(n))
                    .ok_or("invalid alloca size")?;
                let off = compute::allocate(
                    &mut self.bindings.scratch,
                    bytes,
                    if *align == 0 { a } else { *align },
                )?;
                self.b.imm_uint(off)
            }
            Op::Gep {
                src_elem_ty,
                ptr,
                indices,
                ..
            } => {
                let base = self.get(*ptr)?;
                self.gep(base, src_elem_ty, indices)?
            }
            Op::Load {
                ptr,
                align,
                volatile,
            } => {
                let addr = self.get(*ptr)?;
                let (bits, c) = shape(ty)?;
                let a = (*align).max(1);
                if bits < 8 {
                    return Err("unsupported packed boolean load".into());
                }
                if self.cbuf_table_ptrs.contains(ptr) {
                    if (bits, c) != (64, 1) {
                        return Err("unsupported buffer table load".into());
                    }
                    let pair = self.b.load_cbuf(0, addr, 2, 32, 8);
                    alu(self.b, "pack_64_2x32", &[pair])?
                } else {
                    match self.k.values[*ptr as usize].ty {
                        Ty::Pointer { addr_space: 0, .. } if !volatile => {
                            self.b.load_scratch(addr, c, bits, a)
                        }
                        Ty::Pointer { addr_space: 3, .. } if self.b.stage() == Stage::Compute => {
                            self.b.load_shared(addr, c, bits, a, *volatile)
                        }
                        Ty::Pointer {
                            addr_space: 1 | 2, ..
                        } => self.b.load_global(addr, c, bits, a, *volatile),
                        _ => return Err("unsupported AIR load".into()),
                    }
                }
            }
            Op::Store {
                ptr,
                val,
                align,
                volatile,
            } => {
                let addr = self.get(*ptr)?;
                let x = self.get(*val)?;
                let a = (*align).max(1);
                if x.bits() < 8 {
                    return Err("unsupported packed boolean store".into());
                }
                match self.k.values[*ptr as usize].ty {
                    Ty::Pointer { addr_space: 0, .. } if !volatile => {
                        self.b.store_scratch(addr, x, a)
                    }
                    Ty::Pointer { addr_space: 3, .. } if self.b.stage() == Stage::Compute => {
                        self.b.store_shared(addr, x, a, *volatile)
                    }
                    Ty::Pointer { addr_space: 1, .. } => self.b.store_global(addr, x, a, *volatile),
                    _ => return Err("unsupported AIR store".into()),
                }
                return Ok(());
            }
            Op::InsertValue {
                aggregate,
                value,
                indices,
            } => {
                let [field] = indices[..] else {
                    return Err("nested insertvalue".into());
                };
                let mut v = self.value(*aggregate, 0)?;
                *v.get_mut(field as usize)
                    .ok_or("invalid insertvalue field")? = self.get(*value)?;
                return self.set(id()?, v);
            }
            Op::ExtractValue { aggregate, indices } => {
                let [field] = indices[..] else {
                    return Err("nested extractvalue".into());
                };
                *self
                    .value(*aggregate, 0)?
                    .get(field as usize)
                    .ok_or("invalid extractvalue field")?
            }
            Op::ExtractElement { vec, idx } => {
                let v = self.get(*vec)?;
                let i = self.index(*idx)?;
                self.b.extract(v, i)
            }
            Op::InsertElement { vec, elt, idx } => {
                let v = self.get(*vec)?;
                let x = self.get(*elt)?;
                let i = self.index(*idx)?;
                if x.components() != 1 || x.bits() != v.bits() {
                    return Err("invalid insertelement".into());
                }
                self.b.insert(v, x, i)
            }
            Op::ShuffleVector { lhs, rhs, mask } => {
                let x = self.get(*lhs)?;
                let y = self.get(*rhs)?;
                let (bits, c) = shape(ty)?;
                if bits != x.bits() || bits != y.bits() {
                    return Err("invalid shuffle width".into());
                }
                let mut lanes = Vec::new();
                for n in 0..c {
                    let lane = constant_lane(self.k, *mask, n)?;
                    lanes.push(match lane {
                        None | Some(u32::MAX) if self.freeze_undef => self.b.zero(1, bits),
                        None | Some(u32::MAX) => self.b.undef(1, bits),
                        Some(j) if j < x.components() => self.b.channel(x, j),
                        Some(j) if j < x.components() + y.components() => {
                            self.b.channel(y, j - x.components())
                        }
                        _ => return Err("invalid shuffle mask".into()),
                    })
                }
                self.b.vector(&lanes)
            }
            Op::Call {
                callee_name, args, ..
            } => {
                let name = callee_name.as_str();
                match name {
                    "llvm.assume" | "air.get_read_sampler" => return Ok(()),
                    "air.discard_fragment" => {
                        self.b.discard_fragment();
                        return Ok(());
                    }
                    _ if provenance::marker(name) => return Ok(()),
                    _ if name.starts_with("air.get_null_texture_")
                        || name.starts_with("air.get_null_sampler") =>
                    {
                        let (bits, c) = shape(ty)?;
                        self.b.zero(c, bits)
                    }
                    _ if name.starts_with("air.is_null_texture_") => {
                        let p = self.get(*args.first().ok_or("missing null check arg")?)?;
                        let z = self.b.zero(p.components(), p.bits());
                        alu(self.b, "ieq", &[p, z])?
                    }
                    _ if name.starts_with("air.is_uniform") => {
                        if *ty == Ty::Int(1) {
                            self.b.imm_raw(1, &[1])
                        } else {
                            self.get(*args.first().ok_or("missing is_uniform arg")?)?
                        }
                    }
                    _ if name.starts_with("air.is_function_constant_defined") => {
                        let (bits, c) = shape(ty)?;
                        self.b.zero(c, bits)
                    }
                    _ if name.starts_with("air.normalize_function_constant_predicate") => {
                        let x = self.get(*args.first().ok_or("missing fc predicate arg")?)?;
                        let z = self.b.zero(x.components(), x.bits());
                        let nz = alu(self.b, "ine", &[x, z])?;
                        let (bits, _) = shape(ty)?;
                        if bits == 1 {
                            nz
                        } else {
                            self.b.convert(nz, Scalar::Bool, Scalar::Uint, bits)
                        }
                    }
                    "air.wg.barrier" | "air.threadgroup_barrier" => {
                        return compute::barrier(self.b, self.k, args)
                    }
                    "air.sample_texture_2d.v4f32"
                    | "air.read_texture_2d.v4f32"
                    | "air.write_texture_2d.v4f32"
                    | "air.get_width_texture_2d"
                    | "air.get_height_texture_2d" => {
                        use lower_texture::Texture;
                        let (t, op) =
                            lower_texture::decode(self.k, self.ep, self.b.stage(), name, args)?;
                        let texture = self.index(t)?;
                        let rgba = match op {
                            Texture::Write { coord, value } => {
                                let coord = self.get(coord)?;
                                let value = self.get(value)?;
                                self.b.image_store_2d(texture, coord, value);
                                return Ok(());
                            }
                            Texture::Query { lod, component } => {
                                let lod = self.get(lod)?;
                                let size = self.b.texture_query_2d(texture, lod);
                                let v = self.b.channel(size, component);
                                return self.set(id()?, vec![v]);
                            }
                            Texture::Read { coord, offset, lod } => {
                                let c = self.get(coord)?;
                                let delta = self.get(offset)?;
                                let c = alu(self.b, "iadd", &[c, delta])?;
                                let lod = self.get(lod)?;
                                self.b
                                    .texture_2d(TextureOp::Fetch, c, texture, None, Some(lod))
                            }
                            Texture::Sample {
                                sampler,
                                coord,
                                op,
                                lod,
                            } => {
                                let sampler = self.index(sampler)?;
                                let c = self.get(coord)?;
                                let lod = if op == TextureOp::Sample {
                                    None
                                } else {
                                    Some(self.get(lod)?)
                                };
                                self.b.texture_2d(op, c, texture, Some(sampler), lod)
                            }
                        };
                        self.bindings.sampled |= self
                            .ep
                            .args
                            .iter()
                            .any(|a| a.arg.value_id == t && a.binding == Some(0));
                        // Only the color of a non-sparse AIR sample is available.
                        let result = id()?;
                        for user in self.k.blocks.iter().flat_map(|bb| &bb.instrs) {
                            if provenance::operands(&user.kind).contains(&result)
                                && !matches!(&user.kind,Op::ExtractValue{indices,..} if indices==&[0])
                            {
                                return Err("unsupported texture residency result".into());
                            }
                        }
                        let status = self.b.undef(1, 8);
                        return self.set(result, vec![rgba, status]);
                    }
                    _ => {
                        let values = args
                            .iter()
                            .map(|&n| self.get(n))
                            .collect::<Result<Vec<_>>>()?;
                        builtins::math(self.b, name, ty, &values)?
                    }
                }
            }
        };
        self.set(id()?, vec![v])
    }
}

fn constant_lane(k: &AirKernel, id: u32, lane: u32) -> Result<Option<u32>> {
    let constant = |n: u32| {
        k.values
            .get(n as usize)
            .and_then(|v| v.constant.as_ref())
            .ok_or("missing constant")
    };
    let c = match constant(id)? {
        Const::Data(v) => return Ok(Some(*v.get(lane as usize).ok_or("short mask")? as u32)),
        Const::Aggregate(v) => constant(*v.get(lane as usize).ok_or("short mask")?)?,
        other => other,
    };
    if matches!(c, Const::Undef) {
        return Ok(None);
    }
    Ok(Some(c.scalar_bits().ok_or("invalid mask")? as u32))
}

fn cast<'id>(
    b: &mut NirBuilder<'id>,
    opcode: u32,
    x: NirDef<'id>,
    ty: &Ty,
    source: &Ty,
) -> Result<NirDef<'id>> {
    use Scalar::*;
    let (bits, c) = shape(ty)?;
    if opcode == 11 && x.bits() * x.components() == bits * c && bits >= 8 && x.bits() >= 8 {
        return Ok(b.bitcast(x, bits));
    }
    if c != x.components() {
        return Err("invalid cast components".into());
    }
    if bits == 1 && opcode == 0 {
        let one = b.imm_raw(x.bits(), &[1]);
        let low = alu(b, "iand", &[x, one])?;
        let zero = b.zero(c, x.bits());
        return alu(b, "ine", &[low, zero]);
    }
    if x.bits() == 1 && matches!(opcode, 1 | 2) {
        let yes = b.imm_raw(
            bits,
            &vec![if opcode == 2 { u64::MAX } else { 1 }; c as usize],
        );
        let zero = b.zero(c, bits);
        return alu(b, "bcsel", &[x, yes, zero]);
    }
    let (from, to) = match opcode {
        0 | 1 | 9 | 10 => (Uint, Uint),
        2 => (Int, Int),
        3 => (Float, Uint),
        4 => (Float, Int),
        5 => (Uint, Float),
        6 => (Int, Float),
        7 | 8 => (Float, Float),
        12 if matches!(
            source,
            Ty::Pointer {
                addr_space: 1 | 2,
                ..
            }
        ) && matches!(
            ty,
            Ty::Pointer {
                addr_space: 1 | 2,
                ..
            }
        ) =>
        {
            return Ok(x)
        }
        _ => return Err(format!("invalid cast opcode {opcode}")),
    };
    if bits == 1 || x.bits() == 1 || (from == Float && x.bits() < 16) || (to == Float && bits < 16)
    {
        return Err("invalid cast width".into());
    }
    Ok(b.convert(x, from, to, bits))
}

// LLVM LangRef icmp/fcmp predicates. Invert ordered comparisons for the
// unordered ones so that NaN operands retain their LLVM behavior.
fn compare<'id>(
    b: &mut NirBuilder<'id>,
    p: u32,
    x: NirDef<'id>,
    y: NirDef<'id>,
) -> Result<NirDef<'id>> {
    let (op, swap) = match p {
        32 => ("ieq", false),
        33 => ("ine", false),
        34 => ("ult", true),
        35 => ("uge", false),
        36 => ("ult", false),
        37 => ("uge", true),
        38 => ("ilt", true),
        39 => ("ige", false),
        40 => ("ilt", false),
        41 => ("ige", true),
        0 | 15 => return Ok(b.imm_raw(1, &vec![(p == 15) as u64; x.components() as usize])),
        1 | 14 => ("feq", false),
        2 | 13 => ("flt", true),
        3 | 12 => ("fge", false),
        4 | 11 => ("flt", false),
        5 | 10 => ("fge", true),
        6..=9 => {
            let a = alu(b, "feq", &[x, x])?;
            let d = alu(b, "feq", &[y, y])?;
            let ordered = alu(b, "iand", &[a, d])?;
            let v = if matches!(p, 6 | 9) {
                let ne = alu(b, "fneu", &[x, y])?;
                alu(b, "iand", &[ordered, ne])?
            } else {
                ordered
            };
            return if p >= 8 { alu(b, "inot", &[v]) } else { Ok(v) };
        }
        _ => return Err("unknown comparison".into()),
    };
    let args = if swap { [y, x] } else { [x, y] };
    let v = alu(b, op, &args)?;
    if (10..=14).contains(&p) {
        alu(b, "inot", &[v])
    } else {
        Ok(v)
    }
}
