// SPDX-License-Identifier: MIT
use crate::lower_air::{alu, shape, Result};
use crate::{metadata::ArgSemantic as A, nir_ffi::*, provenance::integer, AirKernel, AirType};

pub(crate) fn system_value<'id>(b: &mut NirBuilder<'id>, sem: A) -> Result<NirDef<'id>> {
    Ok(match sem {
        A::ThreadPositionInGrid => b.global_invocation_id(32),
        A::ThreadPositionInThreadgroup => b.local_invocation_id(),
        A::ThreadIndexInThreadgroup => b.local_invocation_index(),
        A::ThreadgroupPositionInGrid => b.workgroup_id(),
        A::ThreadsPerThreadgroup | A::DispatchThreadsPerThreadgroup => b.workgroup_size(),
        A::ThreadgroupsPerGrid => b.num_workgroups(),
        A::ThreadsPerGrid => {
            let wg = b.workgroup_size();
            let ng = b.num_workgroups();
            alu(b, "imul", &[wg, ng])?
        }
        A::ThreadIndexInSimdgroup => b.subgroup_invocation(),
        A::SimdgroupIndexInThreadgroup => b.subgroup_id(),
        A::SimdgroupsPerThreadgroup => b.num_subgroups(),
        A::ThreadsPerSimdgroup => b.imm_uint(32),
        A::ThreadIndexInQuadgroup => {
            let lane = b.subgroup_invocation();
            let mask = b.imm_uint(3);
            alu(b, "iand", &[lane, mask])?
        }
        A::QuadgroupIndexInThreadgroup => {
            let lid = b.local_invocation_index();
            let two = b.imm_uint(2);
            alu(b, "ushr", &[lid, two])?
        }
        A::QuadgroupsPerThreadgroup => {
            let wg = b.workgroup_size();
            let wx = b.channel(wg, 0);
            let wy = b.channel(wg, 1);
            let wz = b.channel(wg, 2);
            let xy = alu(b, "imul", &[wx, wy])?;
            let total = alu(b, "imul", &[xy, wz])?;
            let three = b.imm_uint(3);
            let rounded = alu(b, "iadd", &[total, three])?;
            let two = b.imm_uint(2);
            alu(b, "ushr", &[rounded, two])?
        }
        A::ThreadsPerQuadgroup => b.imm_uint(4),
        _ => return Err(format!("unsupported compute input {sem:?}")),
    })
}

fn coerce_bits<'id>(
    b: &mut NirBuilder<'id>,
    v: NirDef<'id>,
    target_bits: u32,
    signed: bool,
) -> Result<NirDef<'id>> {
    if v.bits() == target_bits {
        return Ok(v);
    }
    if target_bits == 1 {
        let z = b.zero(v.components(), v.bits());
        return alu(b, "ine", &[v, z]);
    }
    if v.bits() == 1 {
        let yes = b.imm_raw(
            target_bits,
            &vec![if signed { u64::MAX } else { 1 }; v.components() as usize],
        );
        let z = b.zero(v.components(), target_bits);
        return alu(b, "bcsel", &[v, yes, z]);
    }
    let sc = if signed { Scalar::Int } else { Scalar::Uint };
    Ok(b.convert(v, sc, sc, target_bits))
}

/// Lower MSL 2.x-3.2 `air.simd_*` and `air.quad_*` subgroup/quadgroup calls to
/// Mesa NIR subgroup intrinsics so NAK emits SM75 SHFL / VOTE instructions.
pub(crate) fn subgroup<'id>(
    b: &mut NirBuilder<'id>,
    name: &str,
    ty: &AirType,
    args: &[NirDef<'id>],
) -> Result<NirDef<'id>> {
    let bad = || format!("unsupported subgroup intrinsic or operands @{name}");
    let (dst_bits, _) = shape(ty)?;
    if let Some(q) = name.strip_prefix("air.quad_") {
        let [val, param] = args else {
            return Err(bad());
        };
        let p = coerce_bits(b, *param, 32, false)?;
        let three = b.imm_uint(3);
        let p3 = alu(b, "iand", &[p, three])?;
        if q.starts_with("broadcast") || q.starts_with("shuffle.") || q == "shuffle" {
            return Ok(b.subgroup_shuffle(ShuffleKind::QuadBroadcast, *val, p3));
        }
        if q.starts_with("shuffle_xor") {
            return Ok(b.subgroup_shuffle(ShuffleKind::ShuffleXor, *val, p3));
        }
        let lane = b.subgroup_invocation();
        let qidx = alu(b, "iand", &[lane, three])?;
        if q.starts_with("shuffle_rotate_down") {
            let sum = alu(b, "iadd", &[qidx, p])?;
            let dst = alu(b, "iand", &[sum, three])?;
            return Ok(b.subgroup_shuffle(ShuffleKind::QuadBroadcast, *val, dst));
        }
        if q.starts_with("shuffle_rotate_up") {
            let diff = alu(b, "isub", &[qidx, p])?;
            let dst = alu(b, "iand", &[diff, three])?;
            return Ok(b.subgroup_shuffle(ShuffleKind::QuadBroadcast, *val, dst));
        }
        if q.starts_with("shuffle_down") {
            let sum = alu(b, "iadd", &[qidx, p])?;
            let dst = alu(b, "umin", &[sum, three])?;
            return Ok(b.subgroup_shuffle(ShuffleKind::QuadBroadcast, *val, dst));
        }
        if q.starts_with("shuffle_up") {
            let ok = alu(b, "uge", &[qidx, p])?;
            let diff = alu(b, "isub", &[qidx, p])?;
            let zero = b.imm_uint(0);
            let dst = alu(b, "bcsel", &[ok, diff, zero])?;
            return Ok(b.subgroup_shuffle(ShuffleKind::QuadBroadcast, *val, dst));
        }
        return Err(bad());
    }

    let Some(s) = name.strip_prefix("air.simd_") else {
        return Err(bad());
    };
    let is_float = ty.is_float_or_float_vec();
    let is_signed = s.contains(".s.");

    if s.starts_with("ballot") {
        let [cond] = args else { return Err(bad()) };
        let cond1 = coerce_bits(b, *cond, 1, false)?;
        let mask32 = b.subgroup_ballot(cond1);
        return coerce_bits(b, mask32, dst_bits, false);
    }
    if s.starts_with("active_threads_mask") {
        let t = b.imm_bool(true);
        let mask32 = b.subgroup_ballot(t);
        return coerce_bits(b, mask32, dst_bits, false);
    }
    if s.starts_with("all") {
        let [cond] = args else { return Err(bad()) };
        let cond1 = coerce_bits(b, *cond, 1, false)?;
        let res = b.subgroup_vote_all(cond1);
        return coerce_bits(b, res, dst_bits, false);
    }
    if s.starts_with("any") {
        let [cond] = args else { return Err(bad()) };
        let cond1 = coerce_bits(b, *cond, 1, false)?;
        let res = b.subgroup_vote_any(cond1);
        return coerce_bits(b, res, dst_bits, false);
    }
    if s.starts_with("is_first") {
        if !args.is_empty() {
            return Err(bad());
        }
        let res = b.subgroup_elect();
        return coerce_bits(b, res, dst_bits, false);
    }
    if s == "is_helper_thread" {
        let res = if b.stage() == Stage::Fragment {
            b.is_helper_invocation()
        } else {
            b.imm_bool(false)
        };
        return coerce_bits(b, res, dst_bits, false);
    }
    if s.starts_with("shuffle_and_fill_down") || s.starts_with("shuffle_and_fill_up") {
        if args.len() < 3 {
            return Err(bad());
        }
        let is_down = s.starts_with("shuffle_and_fill_down");
        let data = args[0];
        let fill = args[1];
        let delta = coerce_bits(b, args[2], 32, false)?;
        let modulo = if args.len() >= 4 {
            coerce_bits(b, args[3], 32, false)?
        } else {
            b.imm_uint(32)
        };
        let lane = b.subgroup_invocation();
        let pos = alu(b, "umod", &[lane, modulo])?;
        let base = alu(b, "isub", &[lane, pos])?;
        let (use_fill, in_mod) = if is_down {
            let sum = alu(b, "iadd", &[pos, delta])?;
            let uf = alu(b, "uge", &[sum, modulo])?;
            let wrapped = alu(b, "isub", &[sum, modulo])?;
            (uf, alu(b, "bcsel", &[uf, wrapped, sum])?)
        } else {
            let uf = alu(b, "ult", &[pos, delta])?;
            let pm = alu(b, "iadd", &[pos, modulo])?;
            let wrapped = alu(b, "isub", &[pm, delta])?;
            let plain = alu(b, "isub", &[pos, delta])?;
            (uf, alu(b, "bcsel", &[uf, wrapped, plain])?)
        };
        let src_lane = alu(b, "iadd", &[base, in_mod])?;
        let d_shfl = b.subgroup_shuffle(ShuffleKind::Shuffle, data, src_lane);
        let f_shfl = b.subgroup_shuffle(ShuffleKind::Shuffle, fill, src_lane);
        return alu(b, "bcsel", &[use_fill, f_shfl, d_shfl]);
    }
    if s.starts_with("shuffle_rotate_down") {
        let [val, delta] = args else { return Err(bad()) };
        let lane = b.subgroup_invocation();
        let d = coerce_bits(b, *delta, 32, false)?;
        let sum = alu(b, "iadd", &[lane, d])?;
        let mask = b.imm_uint(31);
        let dst = alu(b, "iand", &[sum, mask])?;
        return Ok(b.subgroup_shuffle(ShuffleKind::Shuffle, *val, dst));
    }
    if s.starts_with("shuffle_rotate_up") {
        let [val, delta] = args else { return Err(bad()) };
        let lane = b.subgroup_invocation();
        let d = coerce_bits(b, *delta, 32, false)?;
        let diff = alu(b, "isub", &[lane, d])?;
        let mask = b.imm_uint(31);
        let dst = alu(b, "iand", &[diff, mask])?;
        return Ok(b.subgroup_shuffle(ShuffleKind::Shuffle, *val, dst));
    }
    if s.starts_with("shuffle_xor") {
        let [val, mask] = args else { return Err(bad()) };
        let m = coerce_bits(b, *mask, 32, false)?;
        return Ok(b.subgroup_shuffle(ShuffleKind::ShuffleXor, *val, m));
    }
    if s.starts_with("shuffle_up") {
        let [val, delta] = args else { return Err(bad()) };
        let d = coerce_bits(b, *delta, 32, false)?;
        return Ok(b.subgroup_shuffle(ShuffleKind::ShuffleUp, *val, d));
    }
    if s.starts_with("shuffle_down") {
        let [val, delta] = args else { return Err(bad()) };
        let d = coerce_bits(b, *delta, 32, false)?;
        return Ok(b.subgroup_shuffle(ShuffleKind::ShuffleDown, *val, d));
    }
    if s.starts_with("shuffle") {
        let [val, idx] = args else { return Err(bad()) };
        let i = coerce_bits(b, *idx, 32, false)?;
        return Ok(b.subgroup_shuffle(ShuffleKind::Shuffle, *val, i));
    }
    if s.starts_with("broadcast_first") {
        let [val] = args else { return Err(bad()) };
        return Ok(b.subgroup_read_first(*val));
    }
    if s.starts_with("broadcast") {
        let [val, idx] = args else { return Err(bad()) };
        let i = coerce_bits(b, *idx, 32, false)?;
        return Ok(b.subgroup_shuffle(ShuffleKind::ReadInvocation, *val, i));
    }

    let [val] = args else { return Err(bad()) };
    let is_bf16 = ty.is_bfloat_or_bfloat_vec();
    let work = if is_bf16 {
        crate::lower_air::bf16_to_f32(b, *val)?
    } else {
        *val
    };
    let (kind, op) = if s.starts_with("prefix_exclusive_sum") {
        (ReduceKind::ExclusiveScan, if is_float { "fadd" } else { "iadd" })
    } else if s.starts_with("prefix_inclusive_sum") {
        (ReduceKind::InclusiveScan, if is_float { "fadd" } else { "iadd" })
    } else if s.starts_with("prefix_exclusive_product") {
        (ReduceKind::ExclusiveScan, if is_float { "fmul" } else { "imul" })
    } else if s.starts_with("prefix_inclusive_product") {
        (ReduceKind::InclusiveScan, if is_float { "fmul" } else { "imul" })
    } else if s.starts_with("sum") {
        (ReduceKind::Reduce, if is_float { "fadd" } else { "iadd" })
    } else if s.starts_with("product") {
        (ReduceKind::Reduce, if is_float { "fmul" } else { "imul" })
    } else if s.starts_with("min") {
        (
            ReduceKind::Reduce,
            if is_float {
                "fmin"
            } else if is_signed {
                "imin"
            } else {
                "umin"
            },
        )
    } else if s.starts_with("max") {
        (
            ReduceKind::Reduce,
            if is_float {
                "fmax"
            } else if is_signed {
                "imax"
            } else {
                "umax"
            },
        )
    } else if s.starts_with("and") {
        (ReduceKind::Reduce, "iand")
    } else if s.starts_with("or") {
        (ReduceKind::Reduce, "ior")
    } else if s.starts_with("xor") {
        (ReduceKind::Reduce, "ixor")
    } else {
        return Err(bad());
    };
    let res = b.subgroup_reduce(kind, op, work).ok_or_else(bad)?;
    if is_bf16 {
        crate::lower_air::f32_to_bf16(b, res)
    } else {
        Ok(res)
    }
}

// air_lower_compute.cpp decodes mem_flags and thread_scope after the callee.
pub(crate) fn barrier(b: &mut NirBuilder<'_>, k: &AirKernel, args: &[u32], subgroup: bool) -> Result<()> {
    let [flags, scope] = args else {
        return Err("invalid workgroup barrier".into());
    };
    let memory = match integer(k, *flags) {
        Some(0) => Memory::None,
        Some(2 | 8) => Memory::Shared,
        Some(1 | 4 | 5) => Memory::Global,
        Some(3 | 6 | 7 | 9..=31) => Memory::SharedAndGlobal,
        _ => return Err("unsupported barrier memory flags".into()),
    };
    let scope = match integer(k, *scope) {
        Some(0) => Scope::Invocation,
        Some(1) => Scope::Workgroup,
        Some(2) => Scope::Device,
        Some(4) => Scope::Subgroup,
        _ => return Err("unsupported barrier scope".into()),
    };
    let exec_scope = if subgroup {
        Scope::Subgroup
    } else {
        Scope::Workgroup
    };
    b.barrier_ex(exec_scope, scope, Ordering::AcquireRelease, memory);
    Ok(())
}

/// Lower `air.atomic.fence(flags, order, scope)` / `air.atomic_thread_fence(...)`.
pub(crate) fn atomic_fence(b: &mut NirBuilder<'_>, k: &AirKernel, args: &[u32]) -> Result<()> {
    let flags = args.first().and_then(|&id| integer(k, id)).unwrap_or(3);
    let mut mem_bits = 0u32;
    if flags & 0x1 != 0 || flags & 0x4 != 0 {
        mem_bits |= 1; // global
    }
    if flags & 0x2 != 0 || flags & 0x8 != 0 {
        mem_bits |= 2; // shared
    }
    let memory = match mem_bits {
        0 => return Ok(()),
        1 => Memory::Global,
        2 => Memory::Shared,
        _ => Memory::SharedAndGlobal,
    };
    let scope = match args.get(2).and_then(|&id| integer(k, id)) {
        Some(0) => Scope::Invocation,
        Some(1) => Scope::Workgroup,
        Some(4) => Scope::Subgroup,
        _ => Scope::Device,
    };
    b.barrier_ex(Scope::None, scope, Ordering::AcquireRelease, memory);
    Ok(())
}

/// Emit a CAS-loop atomic for operations unsupported directly by SM75 hardware
/// (float min/max in global/shared memory, and 64-bit integer RMW in shared memory).
pub(crate) fn atomic_cas_loop<'id>(
    b: &mut NirBuilder<'id>,
    shared: bool,
    addr: NirDef<'id>,
    rhs: NirDef<'id>,
    nir_alu_op: &str,
) -> Result<NirDef<'id>> {
    let bits = rhs.bits();
    let align = (bits / 8).max(1);
    let cur = b.local("cas_old", Scalar::Uint, bits, 1, 0);
    let init = if shared {
        b.load_shared(addr, 1, bits, align, true)
    } else {
        b.load_global(addr, 1, bits, align, true)
    };
    b.store_var(cur, None, init, 1);
    b.push_loop();
    let oldv = b.load_var(cur, None);
    let nextv = alu(b, nir_alu_op, &[oldv, rhs])?;
    let prev = b.atomic(Atomic::CompareExchange, addr, nextv, Some(oldv));
    b.store_var(cur, None, prev, 1);
    let done = alu(b, "ieq", &[prev, oldv])?;
    b.push_if(done);
    b.jump(Jump::Break);
    b.pop_if();
    b.pop_loop();
    Ok(b.load_var(cur, None))
}

pub(crate) fn allocate(total: &mut u32, size: u32, align: u32) -> Result<u32> {
    if size == 0 || !align.is_power_of_two() {
        return Err("invalid AIR memory allocation".into());
    }
    let offset = total
        .checked_next_multiple_of(align)
        .ok_or("allocation alignment overflow")?;
    *total = offset.checked_add(size).ok_or("allocation size overflow")?;
    Ok(offset)
}
