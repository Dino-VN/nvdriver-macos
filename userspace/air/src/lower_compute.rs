// SPDX-License-Identifier: MIT
use crate::lower_air::Result;
use crate::{metadata::ArgSemantic as A, nir_ffi::*, provenance::integer, AirKernel};

pub(crate) fn system_value<'id>(b: &mut NirBuilder<'id>, sem: A) -> Result<NirDef<'id>> {
    Ok(match sem {
        A::ThreadPositionInGrid => b.global_invocation_id(32),
        A::ThreadPositionInThreadgroup => b.local_invocation_id(),
        A::ThreadIndexInThreadgroup => b.local_invocation_index(),
        A::ThreadgroupPositionInGrid => b.workgroup_id(),
        A::ThreadsPerThreadgroup => b.workgroup_size(),
        A::ThreadgroupsPerGrid => b.num_workgroups(),
        A::ThreadIndexInSimdgroup => b.subgroup_invocation(),
        A::SimdgroupIndexInThreadgroup => b.subgroup_id(),
        A::SimdgroupsPerThreadgroup => b.num_subgroups(),
        _ => return Err(format!("unsupported compute input {sem:?}")),
    })
}

// air_lower_compute.cpp decodes mem_flags and thread_scope after the callee.
pub(crate) fn barrier(b: &mut NirBuilder<'_>, k: &AirKernel, args: &[u32]) -> Result<()> {
    let [flags, scope] = args else {
        return Err("invalid workgroup barrier".into());
    };
    let memory = match integer(k, *flags) {
        Some(2 | 8) => Memory::Shared,
        Some(1) => Memory::Global,
        Some(0 | 3) => Memory::SharedAndGlobal,
        _ => return Err("unsupported barrier memory flags".into()),
    };
    let scope = match integer(k, *scope) {
        Some(0 | 1 | 4) => Scope::Workgroup,
        Some(2) => Scope::Device,
        _ => return Err("unsupported barrier scope".into()),
    };
    b.barrier(true, scope, Ordering::AcquireRelease, memory);
    Ok(())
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
