// SPDX-License-Identifier: MIT
//
// Thin C FFI boundary for nvd-air. All `unsafe` code in this crate is confined
// to this file and documented with `// SAFETY:` comments.

use std::ffi::{c_char, c_int, CStr, CString};
use std::ptr;
use std::slice;

use crate::ir::{AirAccess, AirArgKind, AirConstant, AirInstrKind, AirModule, AirType, AirValue};
use crate::parser::parse_air_module;

pub const NVD_AIR_NO_VALUE: u32 = u32::MAX;
pub const NVD_AIR_MAX_OPERANDS: usize = 9;

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct NvdAirType {
    pub kind: u32,
    pub bit_width: u32,
    pub vec_len: u32,
    pub addr_space: u32,
    pub elem_kind: u32,
    pub elem_bits: u32,
    pub byte_size: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NvdAirArgInfo {
    pub arg_index: u32,
    pub value_id: u32,
    pub kind: u32,
    pub buffer_index: u32,
    pub address_space: u32,
    pub access: u32,
    pub type_size: u32,
    pub ty: NvdAirType,
    pub name: *const c_char,
    pub type_name: *const c_char,
    pub type_align: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct NvdAirValueInfo {
    pub ty: NvdAirType,
    pub is_const: bool,
    pub is_float_const: bool,
    pub const_int: i64,
    pub const_float: f64,
    pub const_bits: u64,
    pub kind: NvdAirValueKind,
    pub storage_align: u32,
    pub gep_base: u32,
    pub gep_offset: i64,
}

#[repr(u32)]
#[derive(Default, Clone, Copy)]
pub enum NvdAirValueKind {
    #[default]
    Ssa = 0,
    Constant = 1,
    Undef = 2,
    ConstGep = 3,
    SharedGlobal = 4,
    Unsupported = 5,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NvdAirInstr {
    pub opcode: u32,
    pub result_id: u32,
    pub result_type: NvdAirType,
    pub subop: u32,
    pub flags: u32,
    pub elem_size_bytes: u32,
    pub align: u32,
    pub true_bb: u32,
    pub false_bb: u32,
    pub has_cond: bool,
    pub num_operands: u32,
    pub operands: [u32; NVD_AIR_MAX_OPERANDS],
    pub phi_blocks: [u32; NVD_AIR_MAX_OPERANDS],
    pub callee_name: *const c_char,
    pub gep_strides: [u32; NVD_AIR_MAX_OPERANDS - 1],
}

/// Owned C-string storage tied to the lifetime of `NvdAirModuleHandle`.
pub struct NvdAirModuleHandle {
    module: AirModule,
    target_triple_c: CString,
    kernel_names_c: Vec<CString>,
    arg_strings_c: Vec<Vec<(CString, CString)>>, // [kernel][arg] -> (name, type_name)
    callee_strings_c: Vec<Vec<Vec<Option<CString>>>>, // [kernel][bb][instr]
}

fn to_c_string_lossy(s: &str) -> CString {
    let clean: Vec<u8> = s.bytes().filter(|&b| b != 0).collect();
    CString::new(clean).unwrap_or_else(|_| CString::new("").unwrap())
}

fn type_kind_code(ty: &AirType) -> (u32, u32) {
    match ty {
        AirType::Void => (0, 0),
        AirType::Int(bits) => (1, *bits),
        AirType::Half => (2, 16),
        AirType::Float => (3, 32),
        AirType::Double => (4, 64),
        AirType::Pointer { .. } => (5, 64),
        AirType::Vector { elem, .. } => {
            let (_, bits) = type_kind_code(elem);
            (6, bits)
        }
        AirType::Array { .. } => (7, 0),
        AirType::Struct { .. } => (8, 0),
        AirType::Function { .. } => (9, 0),
        AirType::Label => (10, 0),
        AirType::Opaque => (11, 0),
    }
}

fn convert_type(ty: &AirType) -> NvdAirType {
    let (kind, bit_width) = type_kind_code(ty);
    let mut out = NvdAirType {
        kind,
        bit_width,
        vec_len: 0,
        addr_space: 0,
        elem_kind: 0,
        elem_bits: 0,
        byte_size: ty.byte_size(),
    };
    match ty {
        AirType::Pointer {
            pointee,
            addr_space,
        } => {
            let (ek, eb) = type_kind_code(pointee);
            out.addr_space = *addr_space;
            out.elem_kind = ek;
            out.elem_bits = eb;
            out.byte_size = pointee.storage_layout().map_or(0, |(size, _)| size);
        }
        AirType::Vector { elem, len } => {
            let (ek, eb) = type_kind_code(elem);
            out.vec_len = *len;
            out.elem_kind = ek;
            out.elem_bits = eb;
        }
        _ => {}
    }
    out
}

fn write_err(err_buf: *mut c_char, err_buf_len: usize, msg: &str) {
    if err_buf.is_null() || err_buf_len == 0 {
        return;
    }
    let bytes = msg.as_bytes();
    let copy_len = bytes.len().min(err_buf_len - 1);
    // SAFETY: Caller guarantees `err_buf` is valid for `err_buf_len` writable bytes.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), err_buf as *mut u8, copy_len);
        *err_buf.add(copy_len) = 0;
    }
}

#[no_mangle]
pub extern "C" fn nvd_air_parse(
    data: *const u8,
    len: usize,
    err_buf: *mut c_char,
    err_buf_len: usize,
) -> *mut NvdAirModuleHandle {
    if data.is_null() || len == 0 {
        write_err(err_buf, err_buf_len, "null or empty input buffer");
        return ptr::null_mut();
    }
    // SAFETY: Caller guarantees `data` is valid for `len` readable bytes for this call.
    let slice = unsafe { slice::from_raw_parts(data, len) };
    let module = match parse_air_module(slice) {
        Ok(m) => m,
        Err(e) => {
            write_err(err_buf, err_buf_len, &e.0);
            return ptr::null_mut();
        }
    };

    let target_triple_c = to_c_string_lossy(&module.target_triple);
    let kernel_names_c = module
        .kernels
        .iter()
        .map(|k| to_c_string_lossy(&k.name))
        .collect();
    let arg_strings_c = module
        .kernels
        .iter()
        .map(|k| {
            k.args
                .iter()
                .map(|a| (to_c_string_lossy(&a.name), to_c_string_lossy(&a.type_name)))
                .collect()
        })
        .collect();
    let callee_strings_c = module
        .kernels
        .iter()
        .map(|k| {
            k.blocks
                .iter()
                .map(|bb| {
                    bb.instrs
                        .iter()
                        .map(|ins| match &ins.kind {
                            AirInstrKind::Call { callee_name, .. } => {
                                Some(to_c_string_lossy(callee_name))
                            }
                            _ => None,
                        })
                        .collect()
                })
                .collect()
        })
        .collect();

    let handle = Box::new(NvdAirModuleHandle {
        module,
        target_triple_c,
        kernel_names_c,
        arg_strings_c,
        callee_strings_c,
    });
    Box::into_raw(handle)
}

#[no_mangle]
pub extern "C" fn nvd_air_free(mod_ptr: *mut NvdAirModuleHandle) {
    if !mod_ptr.is_null() {
        // SAFETY: `mod_ptr` was allocated by `Box::into_raw` in `nvd_air_parse`.
        unsafe {
            drop(Box::from_raw(mod_ptr));
        }
    }
}

#[no_mangle]
pub extern "C" fn nvd_air_dump_ir(mod_ptr: *const NvdAirModuleHandle) -> *mut c_char {
    if mod_ptr.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: Caller guarantees `mod_ptr` is a valid `NvdAirModuleHandle`.
    let handle = unsafe { &*mod_ptr };
    let text = handle.module.dump_ir();
    to_c_string_lossy(&text).into_raw()
}

#[no_mangle]
pub extern "C" fn nvd_air_free_string(s: *mut c_char) {
    if !s.is_null() {
        // SAFETY: `s` was allocated by `CString::into_raw` in `nvd_air_dump_ir`.
        unsafe {
            drop(CString::from_raw(s));
        }
    }
}

#[no_mangle]
pub extern "C" fn nvd_air_target_triple(mod_ptr: *const NvdAirModuleHandle) -> *const c_char {
    if mod_ptr.is_null() {
        return ptr::null();
    }
    // SAFETY: Caller guarantees `mod_ptr` is a valid `NvdAirModuleHandle`.
    let handle = unsafe { &*mod_ptr };
    handle.target_triple_c.as_ptr()
}

#[no_mangle]
pub extern "C" fn nvd_air_kernel_count(mod_ptr: *const NvdAirModuleHandle) -> u32 {
    if mod_ptr.is_null() {
        return 0;
    }
    // SAFETY: Caller guarantees `mod_ptr` is a valid `NvdAirModuleHandle`.
    let handle = unsafe { &*mod_ptr };
    handle.module.kernels.len() as u32
}

#[no_mangle]
pub extern "C" fn nvd_air_find_kernel(
    mod_ptr: *const NvdAirModuleHandle,
    name: *const c_char,
) -> c_int {
    if mod_ptr.is_null() || name.is_null() {
        return -1;
    }
    // SAFETY: Caller guarantees `mod_ptr` is valid and `name` is NUL-terminated.
    let (handle, cname) = unsafe { (&*mod_ptr, CStr::from_ptr(name)) };
    let Ok(name_str) = cname.to_str() else {
        return -1;
    };
    for (i, k) in handle.module.kernels.iter().enumerate() {
        if k.name == name_str {
            return i as c_int;
        }
    }
    -1
}

#[no_mangle]
pub extern "C" fn nvd_air_kernel_name(
    mod_ptr: *const NvdAirModuleHandle,
    kidx: u32,
) -> *const c_char {
    if mod_ptr.is_null() {
        return ptr::null();
    }
    // SAFETY: Caller guarantees `mod_ptr` is valid.
    let handle = unsafe { &*mod_ptr };
    handle
        .kernel_names_c
        .get(kidx as usize)
        .map(|s| s.as_ptr())
        .unwrap_or(ptr::null())
}

#[no_mangle]
pub extern "C" fn nvd_air_kernel_arg_count(mod_ptr: *const NvdAirModuleHandle, kidx: u32) -> u32 {
    if mod_ptr.is_null() {
        return 0;
    }
    // SAFETY: Caller guarantees `mod_ptr` is valid.
    let handle = unsafe { &*mod_ptr };
    handle
        .module
        .kernels
        .get(kidx as usize)
        .map(|k| k.args.len() as u32)
        .unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn nvd_air_kernel_arg_info(
    mod_ptr: *const NvdAirModuleHandle,
    kidx: u32,
    aidx: u32,
    out: *mut NvdAirArgInfo,
) -> bool {
    if mod_ptr.is_null() || out.is_null() {
        return false;
    }
    // SAFETY: Caller guarantees `mod_ptr` and `out` are valid pointers.
    let handle = unsafe { &*mod_ptr };
    let Some(k) = handle.module.kernels.get(kidx as usize) else {
        return false;
    };
    let Some(a) = k.args.get(aidx as usize) else {
        return false;
    };
    let (name_c, ty_name_c) = &handle.arg_strings_c[kidx as usize][aidx as usize];
    let kind = match a.kind {
        AirArgKind::Unknown => 0,
        AirArgKind::Buffer => 1,
        AirArgKind::ThreadPositionInGrid => 2,
        AirArgKind::ThreadPositionInThreadgroup => 3,
        AirArgKind::ThreadgroupPositionInGrid => 4,
        AirArgKind::ThreadsPerThreadgroup => 5,
        AirArgKind::ThreadIndexInThreadgroup => 6,
        AirArgKind::VertexId => 7,
        AirArgKind::InstanceId => 8,
        AirArgKind::Texture => 9,
        AirArgKind::Sampler => 10,
        AirArgKind::FragmentPosition => 11,
    };
    let access = match a.access {
        AirAccess::Unknown => 0,
        AirAccess::Read => 1,
        AirAccess::Write => 2,
        AirAccess::ReadWrite => 3,
    };
    let info = NvdAirArgInfo {
        arg_index: a.arg_index,
        value_id: a.value_id,
        kind,
        buffer_index: a.buffer_index,
        address_space: a.address_space,
        access,
        type_size: a.type_size,
        ty: convert_type(&a.ty),
        name: name_c.as_ptr(),
        type_name: ty_name_c.as_ptr(),
        type_align: if a.type_align != 0 {
            a.type_align
        } else if let AirType::Pointer { pointee, .. } = &a.ty {
            pointee.storage_layout().map_or(0, |(_, align)| align)
        } else {
            0
        },
    };
    // SAFETY: `out` is non-null and caller-provided for writing one `NvdAirArgInfo`.
    unsafe {
        *out = info;
    }
    true
}

#[no_mangle]
pub extern "C" fn nvd_air_kernel_value_count(mod_ptr: *const NvdAirModuleHandle, kidx: u32) -> u32 {
    if mod_ptr.is_null() {
        return 0;
    }
    // SAFETY: Caller guarantees `mod_ptr` is valid.
    let handle = unsafe { &*mod_ptr };
    handle
        .module
        .kernels
        .get(kidx as usize)
        .map(|k| k.values.len() as u32)
        .unwrap_or(0)
}

fn constant_gep_offset(values: &[AirValue], elem: &AirType, indices: &[u32]) -> Option<i64> {
    let mut types = elem.gep_index_types();
    let mut offset = 0i64;
    for &idx in indices {
        let (stride, _) = types.next()?.storage_layout()?;
        let val = values.get(idx as usize)?;
        let AirType::Int(bits @ 1..=64) = val.ty else {
            return None;
        };
        let raw = val.constant.as_ref()?.scalar_bits()?;
        let shift = 64 - bits;
        let index = ((raw << shift) as i64) >> shift;
        offset = offset.wrapping_add(index.wrapping_mul(i64::from(stride)));
    }
    Some(offset)
}

#[no_mangle]
pub extern "C" fn nvd_air_value_info(
    mod_ptr: *const NvdAirModuleHandle,
    kidx: u32,
    val_id: u32,
    out: *mut NvdAirValueInfo,
) -> bool {
    if mod_ptr.is_null() || out.is_null() {
        return false;
    }
    // SAFETY: Caller guarantees `mod_ptr` and `out` are valid pointers.
    let handle = unsafe { &*mod_ptr };
    let Some(k) = handle.module.kernels.get(kidx as usize) else {
        return false;
    };
    let Some(v) = k.values.get(val_id as usize) else {
        return false;
    };

    let mut info = NvdAirValueInfo {
        ty: convert_type(&v.ty),
        ..Default::default()
    };
    if let Some(global) = &v.global {
        if let AirType::Pointer {
            pointee,
            addr_space: 3,
        } = &v.ty
        {
            info.kind = NvdAirValueKind::Unsupported;
            let init = global.initializer.and_then(|id| k.values.get(id as usize));
            if matches!(
                init.and_then(|v| v.constant.as_ref()),
                Some(AirConstant::Undef)
            ) {
                if let Some((_, align)) = pointee.storage_layout() {
                    info.kind = NvdAirValueKind::SharedGlobal;
                    info.storage_align = align.max(global.align);
                }
            }
        }
    }
    if let Some(c) = &v.constant {
        info.is_const = true;
        info.kind = NvdAirValueKind::Constant;
        match c {
            AirConstant::Null => {
                info.is_float_const = v.ty.is_float_or_float_vec();
                info.const_int = 0;
                info.const_float = 0.0;
                info.const_bits = 0;
            }
            AirConstant::Int(i) => {
                info.const_int = *i;
                info.const_bits = *i as u64;
            }
            AirConstant::Float32(f) => {
                info.is_float_const = true;
                info.const_float = *f as f64;
                info.const_bits = f.to_bits() as u64;
            }
            AirConstant::Float64(f) => {
                info.is_float_const = true;
                info.const_float = *f;
                info.const_bits = f.to_bits();
            }
            AirConstant::Float16Bits(bits) => {
                info.is_float_const = true;
                info.const_bits = *bits as u64;
            }
            AirConstant::Undef => info.kind = NvdAirValueKind::Undef,
            AirConstant::Aggregate(_) | AirConstant::Data(_) => {}
            AirConstant::Gep {
                src_elem_ty,
                ptr,
                indices,
            } => {
                if let Some(offset) = constant_gep_offset(&k.values, src_elem_ty, indices) {
                    info.kind = NvdAirValueKind::ConstGep;
                    info.gep_base = *ptr;
                    info.gep_offset = offset;
                } else {
                    info.kind = NvdAirValueKind::Unsupported;
                }
            }
            AirConstant::Unsupported(_) => info.kind = NvdAirValueKind::Unsupported,
        }
    }
    // SAFETY: `out` is non-null and caller-provided for writing one `NvdAirValueInfo`.
    unsafe {
        *out = info;
    }
    true
}

#[no_mangle]
pub extern "C" fn nvd_air_constant_lane(
    mod_ptr: *const NvdAirModuleHandle,
    kidx: u32,
    val_id: u32,
    lane: u32,
    bits: *mut u64,
    is_undef: *mut bool,
) -> bool {
    if mod_ptr.is_null() || bits.is_null() || is_undef.is_null() {
        return false;
    }
    // SAFETY: Caller guarantees `mod_ptr` is valid.
    let handle = unsafe { &*mod_ptr };
    let value = || {
        let k = handle.module.kernels.get(kidx as usize)?;
        let val = k.values.get(val_id as usize)?;
        let lanes = match val.ty {
            AirType::Vector { len, .. } => len,
            _ => 1,
        };
        if lane >= lanes {
            return None;
        }
        let constant = match val.constant.as_ref()? {
            AirConstant::Data(data) => return Some((*data.get(lane as usize)?, false)),
            AirConstant::Aggregate(elems) => {
                let id = *elems.get(lane as usize)?;
                k.values.get(id as usize)?.constant.as_ref()?
            }
            c => c,
        };
        match constant {
            AirConstant::Undef => Some((0, true)),
            c => Some((c.scalar_bits()?, false)),
        }
    };
    let Some((value, undef)) = value() else {
        return false;
    };
    // SAFETY: The caller provides writable pointers for one value and flag.
    unsafe {
        *bits = value;
        *is_undef = undef;
    }
    true
}

#[no_mangle]
pub extern "C" fn nvd_air_kernel_block_count(mod_ptr: *const NvdAirModuleHandle, kidx: u32) -> u32 {
    if mod_ptr.is_null() {
        return 0;
    }
    // SAFETY: Caller guarantees `mod_ptr` is valid.
    let handle = unsafe { &*mod_ptr };
    handle
        .module
        .kernels
        .get(kidx as usize)
        .map(|k| k.blocks.len() as u32)
        .unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn nvd_air_block_instr_count(
    mod_ptr: *const NvdAirModuleHandle,
    kidx: u32,
    bb_idx: u32,
) -> u32 {
    if mod_ptr.is_null() {
        return 0;
    }
    // SAFETY: Caller guarantees `mod_ptr` is valid.
    let handle = unsafe { &*mod_ptr };
    handle
        .module
        .kernels
        .get(kidx as usize)
        .and_then(|k| k.blocks.get(bb_idx as usize))
        .map(|bb| bb.instrs.len() as u32)
        .unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn nvd_air_block_instr(
    mod_ptr: *const NvdAirModuleHandle,
    kidx: u32,
    bb_idx: u32,
    iidx: u32,
    out: *mut NvdAirInstr,
) -> bool {
    if mod_ptr.is_null() || out.is_null() {
        return false;
    }
    // SAFETY: Caller guarantees `mod_ptr` and `out` are valid pointers.
    let handle = unsafe { &*mod_ptr };
    let Some(ins) = handle
        .module
        .kernels
        .get(kidx as usize)
        .and_then(|k| k.blocks.get(bb_idx as usize))
        .and_then(|bb| bb.instrs.get(iidx as usize))
    else {
        return false;
    };

    let mut c = NvdAirInstr {
        opcode: 0,
        result_id: ins.result_id.unwrap_or(NVD_AIR_NO_VALUE),
        result_type: convert_type(&ins.result_ty),
        subop: 0,
        flags: 0,
        elem_size_bytes: 0,
        align: 0,
        true_bb: 0,
        false_bb: 0,
        has_cond: false,
        num_operands: 0,
        operands: [0; NVD_AIR_MAX_OPERANDS],
        phi_blocks: [0; NVD_AIR_MAX_OPERANDS],
        callee_name: ptr::null(),
        gep_strides: [0; NVD_AIR_MAX_OPERANDS - 1],
    };

    match &ins.kind {
        AirInstrKind::BinOp {
            opcode,
            lhs,
            rhs,
            flags,
        } => {
            c.opcode = 1;
            c.subop = *opcode;
            c.flags = *flags;
            c.num_operands = 2;
            c.operands[0] = *lhs;
            c.operands[1] = *rhs;
        }
        AirInstrKind::Cast { opcode, src } => {
            c.opcode = 2;
            c.subop = *opcode;
            c.num_operands = 1;
            c.operands[0] = *src;
        }
        AirInstrKind::Gep {
            inbounds,
            src_elem_ty,
            ptr,
            indices,
        } => {
            c.opcode = 3;
            c.flags = if *inbounds { 1 } else { 0 };
            c.operands[0] = *ptr;
            if indices.len() >= NVD_AIR_MAX_OPERANDS {
                return false;
            }
            c.num_operands = (1 + indices.len()) as u32;
            c.operands[1..1 + indices.len()].copy_from_slice(indices);
            for (stride, ty) in c.gep_strides.iter_mut().zip(src_elem_ty.gep_index_types()) {
                *stride = ty.storage_layout().map_or(0, |(size, _)| size);
            }
            c.elem_size_bytes = c.gep_strides[0];
        }
        AirInstrKind::Alloca { count, align } => {
            c.opcode = 16;
            c.num_operands = 1;
            c.operands[0] = *count;
            if let AirType::Pointer { pointee, .. } = &ins.result_ty {
                if let Some((size, natural_align)) = pointee.storage_layout() {
                    c.elem_size_bytes = size;
                    c.align = if *align == 0 { natural_align } else { *align };
                }
            }
        }
        AirInstrKind::Load {
            ptr,
            align,
            volatile,
        } => {
            c.opcode = 4;
            c.align = *align;
            c.flags = if *volatile { 1 } else { 0 };
            c.num_operands = 1;
            c.operands[0] = *ptr;
        }
        AirInstrKind::Store {
            ptr,
            val,
            align,
            volatile,
        } => {
            c.opcode = 5;
            c.align = *align;
            c.flags = if *volatile { 1 } else { 0 };
            c.num_operands = 2;
            c.operands[0] = *ptr;
            c.operands[1] = *val;
        }
        AirInstrKind::ICmp { pred, lhs, rhs } => {
            c.opcode = 6;
            c.subop = *pred;
            c.num_operands = 2;
            c.operands[0] = *lhs;
            c.operands[1] = *rhs;
        }
        AirInstrKind::FCmp { pred, lhs, rhs } => {
            c.opcode = 7;
            c.subop = *pred;
            c.num_operands = 2;
            c.operands[0] = *lhs;
            c.operands[1] = *rhs;
        }
        AirInstrKind::Br {
            true_bb,
            false_bb,
            cond,
        } => {
            c.opcode = 8;
            c.true_bb = *true_bb;
            if let (Some(fbb), Some(cond_id)) = (false_bb, cond) {
                c.has_cond = true;
                c.false_bb = *fbb;
                c.num_operands = 1;
                c.operands[0] = *cond_id;
            }
        }
        AirInstrKind::Ret { val } => {
            c.opcode = 9;
            if let Some(v) = val {
                c.num_operands = 1;
                c.operands[0] = *v;
            }
        }
        AirInstrKind::Select {
            cond,
            true_val,
            false_val,
        } => {
            c.opcode = 10;
            c.num_operands = 3;
            c.operands[0] = *cond;
            c.operands[1] = *true_val;
            c.operands[2] = *false_val;
        }
        AirInstrKind::Phi { incoming } => {
            c.opcode = 11;
            let n = incoming.len().min(NVD_AIR_MAX_OPERANDS);
            for (i, &(v, b)) in incoming.iter().take(n).enumerate() {
                c.operands[i] = v;
                c.phi_blocks[i] = b;
            }
            c.num_operands = n as u32;
        }
        AirInstrKind::ExtractValue { aggregate, indices } => {
            if let [index] = indices.as_slice() {
                c.opcode = 17;
                c.num_operands = 1;
                c.operands[0] = *aggregate;
                c.subop = *index;
            }
        }
        AirInstrKind::ExtractElement { vec, idx } => {
            c.opcode = 12;
            c.num_operands = 2;
            c.operands[0] = *vec;
            c.operands[1] = *idx;
        }
        AirInstrKind::InsertElement { vec, elt, idx } => {
            c.opcode = 13;
            c.num_operands = 3;
            c.operands[0] = *vec;
            c.operands[1] = *elt;
            c.operands[2] = *idx;
        }
        AirInstrKind::ShuffleVector { lhs, rhs, mask } => {
            c.opcode = 15;
            c.num_operands = 3;
            c.operands[..3].copy_from_slice(&[*lhs, *rhs, *mask]);
        }
        AirInstrKind::Call { args, flags, .. } => {
            c.opcode = 14;
            c.flags = *flags;
            if args.len() > NVD_AIR_MAX_OPERANDS {
                return false;
            }
            let n = args.len();
            for (i, &a) in args.iter().take(n).enumerate() {
                c.operands[i] = a;
            }
            c.num_operands = n as u32;
            if let Some(cs) =
                &handle.callee_strings_c[kidx as usize][bb_idx as usize][iidx as usize]
            {
                c.callee_name = cs.as_ptr();
            }
        }
        AirInstrKind::Unknown { .. } => {
            c.opcode = 0;
        }
    }

    // SAFETY: `out` is non-null and caller-provided for writing one `NvdAirInstr`.
    unsafe {
        *out = c;
    }
    true
}

#[no_mangle]
pub extern "C" fn nvd_air_phi_incoming(
    mod_ptr: *const NvdAirModuleHandle,
    kidx: u32,
    bb_idx: u32,
    iidx: u32,
    incoming: u32,
    value: *mut u32,
    predecessor: *mut u32,
) -> bool {
    if mod_ptr.is_null() || value.is_null() || predecessor.is_null() {
        return false;
    }
    // SAFETY: Caller guarantees `mod_ptr` is valid.
    let handle = unsafe { &*mod_ptr };
    let Some(AirInstrKind::Phi { incoming: inputs }) = handle
        .module
        .kernels
        .get(kidx as usize)
        .and_then(|k| k.blocks.get(bb_idx as usize))
        .and_then(|bb| bb.instrs.get(iidx as usize))
        .map(|ins| &ins.kind)
    else {
        return false;
    };
    let Some(&(val, pred)) = inputs.get(incoming as usize) else {
        return false;
    };
    // SAFETY: The caller provides writable pointers for the two IDs.
    unsafe {
        *value = val;
        *predecessor = pred;
    }
    true
}

#[no_mangle]
pub extern "C" fn nvd_air_shader_stage(mod_ptr: *const NvdAirModuleHandle, index: u32) -> u32 {
    if mod_ptr.is_null() {
        return u32::MAX;
    }
    // SAFETY: Caller provides a live parser handle, checked for null above.
    let handle = unsafe { &*mod_ptr };
    handle
        .module
        .kernels
        .get(index as usize)
        .map_or(u32::MAX, |entry| entry.stage)
}

#[no_mangle]
pub extern "C" fn nvd_air_shader_output_kind(
    mod_ptr: *const NvdAirModuleHandle,
    index: u32,
) -> u32 {
    if mod_ptr.is_null() {
        return 0;
    }
    // SAFETY: Caller provides a live parser handle, checked for null above.
    let handle = unsafe { &*mod_ptr };
    handle
        .module
        .kernels
        .get(index as usize)
        .map_or(0, |entry| entry.output_kind)
}
