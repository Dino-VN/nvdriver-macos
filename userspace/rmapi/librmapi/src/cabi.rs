//! Optional C ABI exports (`nvd_rm_*`) for C / Objective-C / Metal UMD consumers.

use crate::error::LibRmError;
use crate::mock::{MockGpuConfig, MockTransport};
use crate::transport::{MapMemoryResult, QueueSurfaceImport, RmTransport};
use core::ffi::c_void;
use nvd_uapi::{
    AllocOsEvent, CardInfo, FreeOsEvent, NvStatus, RmAlloc, RmApiVersion, RmControl, RmDupObject,
    RmFree, RmGetEventData, RmMapMemory, RmMapMemoryDma, RmShareObject, RmUnmapMemory,
    RmUnmapMemoryDma,
};

/// Opaque handle representing an open `librmapi` transport session (live IOKit or mock).
pub struct NvdRmHandle {
    inner: Box<dyn RmTransport>,
    mock: bool,
    mock_control_failure: Option<(u32, u32)>,
    mock_alloc_failure: Option<(u32, u32)>,
}

fn err_to_status(err: &LibRmError) -> u32 {
    match err {
        LibRmError::DriverNotLoaded => NvStatus::NOT_READY.0,
        LibRmError::IokitError { .. } => NvStatus::INVALID_DEVICE.0,
        LibRmError::RmStatus(st) => st.0,
        LibRmError::Wire(_) => NvStatus::INVALID_PARAM_STRUCT.0,
        LibRmError::InvalidArgument(_) => NvStatus::INVALID_ARGUMENT.0,
        LibRmError::ProtocolError(_) => NvStatus::INVALID_DATA.0,
        LibRmError::Unsupported(_) => NvStatus::NOT_SUPPORTED.0,
    }
}

/// Opens a live connection to `NVDCore`. Returns null if `NVDCore` is not loaded.
#[cfg(target_os = "macos")]
#[no_mangle]
pub extern "C" fn nvd_rm_open_live() -> *mut NvdRmHandle {
    open_iokit(crate::iokit::IokitTransport::open())
}

/// Opens RM over the NVDAccel2 type-8 queue for the supplied service port.
#[cfg(target_os = "macos")]
#[no_mangle]
pub extern "C" fn nvd_rm_open_accelerator(service: u32) -> *mut NvdRmHandle {
    open_iokit(crate::iokit::IokitTransport::open_accelerator(service))
}

#[cfg(target_os = "macos")]
fn open_iokit(transport: Result<crate::iokit::IokitTransport, LibRmError>) -> *mut NvdRmHandle {
    match transport {
        Ok(t) => Box::into_raw(Box::new(NvdRmHandle {
            inner: Box::new(t),
            mock: false,
            mock_control_failure: None,
            mock_alloc_failure: None,
        })),
        Err(_) => core::ptr::null_mut(),
    }
}

/// Opens an offline mock session simulating an RTX 2060 TU106.
#[no_mangle]
pub extern "C" fn nvd_rm_open_mock() -> *mut NvdRmHandle {
    let t = MockTransport::new(MockGpuConfig::rtx_2060_tu106());
    Box::into_raw(Box::new(NvdRmHandle {
        inner: Box::new(t),
        mock: true,
        mock_control_failure: None,
        mock_alloc_failure: None,
    }))
}

/// Injects one matching control failure in a mock session; refuses live handles.
///
/// # Safety
/// `handle` must be null or a valid, exclusively borrowed RM handle.
#[no_mangle]
pub unsafe extern "C" fn nvd_rm_mock_fail_next_control(
    handle: *mut NvdRmHandle,
    command: u32,
    status: u32,
) -> bool {
    // SAFETY: The caller guarantees a live exclusive handle when non-null.
    let Some(handle) = (unsafe { handle.as_mut() }) else {
        return false;
    };
    if !handle.mock || status == 0 {
        return false;
    }
    handle.mock_control_failure = Some((command, status));
    true
}

/// Injects a matching allocation failure for offline compatibility tests.
///
/// # Safety
/// `handle` must be null or a valid, exclusively borrowed RM handle.
#[no_mangle]
pub unsafe extern "C" fn nvd_rm_mock_fail_next_alloc(
    handle: *mut NvdRmHandle,
    class: u32,
    status: u32,
) -> bool {
    // SAFETY: The caller guarantees exclusive ownership of a non-null handle.
    let Some(handle) = (unsafe { handle.as_mut() }) else {
        return false;
    };
    if !handle.mock || status == 0 {
        return false;
    }
    handle.mock_alloc_failure = Some((class, status));
    true
}

/// Closes and frees an [`NvdRmHandle`].
///
/// # Safety
/// `handle` must be null or a valid pointer previously returned by `nvd_rm_open_*`.
#[no_mangle]
pub unsafe extern "C" fn nvd_rm_close(handle: *mut NvdRmHandle) {
    if !handle.is_null() {
        drop(Box::from_raw(handle));
    }
}

/// Queries discovered GPUs (`CardInfo[]`). Writes actual card count into `*out_count`.
///
/// # Safety
/// `handle`, `out_cards` (capacity `max_cards`), and `out_count` must be valid pointers.
#[no_mangle]
pub unsafe extern "C" fn nvd_rm_card_info(
    handle: *mut NvdRmHandle,
    out_cards: *mut CardInfo,
    max_cards: usize,
    out_count: *mut usize,
) -> u32 {
    if handle.is_null() || out_count.is_null() || (max_cards > 0 && out_cards.is_null()) {
        return NvStatus::INVALID_ARGUMENT.0;
    }
    let h = &mut *handle;
    match h.inner.card_info() {
        Ok(cards) => {
            *out_count = cards.len();
            let copy_n = cards.len().min(max_cards);
            if copy_n > 0 {
                core::ptr::copy_nonoverlapping(cards.as_ptr(), out_cards, copy_n);
            }
            NvStatus::OK.0
        }
        Err(e) => err_to_status(&e),
    }
}

/// Negotiates RM API version (`RmApiVersion`).
///
/// # Safety
/// `handle` and `req` must be valid non-null pointers.
#[no_mangle]
pub unsafe extern "C" fn nvd_rm_negotiate_version(
    handle: *mut NvdRmHandle,
    req: *mut RmApiVersion,
) -> u32 {
    if handle.is_null() || req.is_null() {
        return NvStatus::INVALID_ARGUMENT.0;
    }
    match (*handle).inner.negotiate_version(&mut *req) {
        Ok(()) => NvStatus::OK.0,
        Err(e) => err_to_status(&e),
    }
}

/// Issues `NvdSelector::RmAlloc`.
///
/// # Safety
/// `handle` and `req` must be non-null; if `req.params_size > 0`, `params` must point to
/// `req.params_size` writable bytes (or `params` is null when `params_size == 0`).
#[no_mangle]
pub unsafe extern "C" fn nvd_rm_alloc(
    handle: *mut NvdRmHandle,
    req: *mut RmAlloc,
    params: *mut c_void,
) -> u32 {
    if handle.is_null() || req.is_null() {
        return NvStatus::INVALID_ARGUMENT.0;
    }
    let r = &mut *req;
    let slice = if r.params_size == 0 {
        &mut []
    } else if params.is_null() {
        return NvStatus::INVALID_POINTER.0;
    } else {
        core::slice::from_raw_parts_mut(params.cast::<u8>(), r.params_size as usize)
    };
    if let Some((class, status)) = (*handle).mock_alloc_failure {
        if r.class == class {
            (*handle).mock_alloc_failure = None;
            r.status = status;
            return status;
        }
    }
    match (*handle).inner.rm_alloc(r, slice) {
        Ok(()) => r.status,
        Err(e) => err_to_status(&e),
    }
}

/// Imports an IOSurface as RM memory on an NVDAccel2 queue.
///
/// # Safety
/// `handle` must be null or exclusively borrowed. Keep the surface and its
/// mapping alive until DMA has completed and the imported handle is freed.
#[no_mangle]
pub unsafe extern "C" fn nvd_rm_import_iosurface(
    handle: *mut NvdRmHandle,
    client: u32,
    device: u32,
    memory: u32,
    surface_id: u32,
    bytes: u64,
    user_address: u64,
) -> u32 {
    // SAFETY: The caller guarantees exclusive access to a non-null handle.
    let Some(handle) = (unsafe { handle.as_mut() }) else {
        return NvStatus::INVALID_ARGUMENT.0;
    };
    let request = QueueSurfaceImport::new(client, device, memory, surface_id, bytes, user_address);
    match request.and_then(|req| handle.inner.import_iosurface(req)) {
        Ok(()) => NvStatus::OK.0,
        Err(e) => err_to_status(&e),
    }
}

/// Issues `NvdSelector::RmControl`.
///
/// # Safety
/// `handle` and `req` must be non-null; `params` must span `req.params_size` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn nvd_rm_control(
    handle: *mut NvdRmHandle,
    req: *mut RmControl,
    params: *mut c_void,
) -> u32 {
    if handle.is_null() || req.is_null() {
        return NvStatus::INVALID_ARGUMENT.0;
    }
    let r = &mut *req;
    let slice = if r.params_size == 0 {
        &mut []
    } else if params.is_null() {
        return NvStatus::INVALID_POINTER.0;
    } else {
        core::slice::from_raw_parts_mut(params.cast::<u8>(), r.params_size as usize)
    };
    if let Some((command, status)) = (*handle).mock_control_failure {
        if r.cmd == command {
            (*handle).mock_control_failure = None;
            r.status = status;
            return status;
        }
    }
    match (*handle).inner.rm_control(r, slice) {
        Ok(()) => r.status,
        Err(e) => err_to_status(&e),
    }
}

/// Issues `NvdSelector::RmFree`.
///
/// # Safety
/// `handle` and `req` must be non-null.
#[no_mangle]
pub unsafe extern "C" fn nvd_rm_free(handle: *mut NvdRmHandle, req: *mut RmFree) -> u32 {
    if handle.is_null() || req.is_null() {
        return NvStatus::INVALID_ARGUMENT.0;
    }
    let r = &mut *req;
    match (*handle).inner.rm_free(r) {
        Ok(()) => r.status,
        Err(e) => err_to_status(&e),
    }
}

/// Issues `NvdSelector::RmMapMemory` and returns CPU VA + key + size.
///
/// # Safety
/// `handle`, `req`, `out_va`, `out_size` must be valid pointers.
#[no_mangle]
pub unsafe extern "C" fn nvd_rm_map_memory(
    handle: *mut NvdRmHandle,
    req: *mut RmMapMemory,
    out_va: *mut u64,
    out_size: *mut u64,
) -> u32 {
    if handle.is_null() || req.is_null() {
        return NvStatus::INVALID_ARGUMENT.0;
    }
    let r = &mut *req;
    match (*handle).inner.rm_map_memory(r) {
        Ok(MapMemoryResult {
            virtual_address,
            mapped_size,
            ..
        }) => {
            if !out_va.is_null() {
                *out_va = virtual_address;
            }
            if !out_size.is_null() {
                *out_size = mapped_size;
            }
            r.status
        }
        Err(e) => err_to_status(&e),
    }
}

/// Issues `NvdSelector::RmUnmapMemory`.
///
/// # Safety
/// `handle` and `req` must be non-null.
#[no_mangle]
pub unsafe extern "C" fn nvd_rm_unmap_memory(
    handle: *mut NvdRmHandle,
    req: *mut RmUnmapMemory,
) -> u32 {
    if handle.is_null() || req.is_null() {
        return NvStatus::INVALID_ARGUMENT.0;
    }
    let r = &mut *req;
    match (*handle).inner.rm_unmap_memory(r) {
        Ok(()) => r.status,
        Err(e) => err_to_status(&e),
    }
}

/// Issues `NvdSelector::RmMapMemoryDma`.
///
/// # Safety
/// `handle` and `req` must be non-null.
#[no_mangle]
pub unsafe extern "C" fn nvd_rm_map_memory_dma(
    handle: *mut NvdRmHandle,
    req: *mut RmMapMemoryDma,
) -> u32 {
    if handle.is_null() || req.is_null() {
        return NvStatus::INVALID_ARGUMENT.0;
    }
    let r = &mut *req;
    match (*handle).inner.rm_map_memory_dma(r) {
        Ok(()) => r.status,
        Err(e) => err_to_status(&e),
    }
}

/// Issues `NvdSelector::RmUnmapMemoryDma`.
///
/// # Safety
/// `handle` and `req` must be non-null.
#[no_mangle]
pub unsafe extern "C" fn nvd_rm_unmap_memory_dma(
    handle: *mut NvdRmHandle,
    req: *mut RmUnmapMemoryDma,
) -> u32 {
    if handle.is_null() || req.is_null() {
        return NvStatus::INVALID_ARGUMENT.0;
    }
    let r = &mut *req;
    match (*handle).inner.rm_unmap_memory_dma(r) {
        Ok(()) => r.status,
        Err(e) => err_to_status(&e),
    }
}

/// Issues `NvdSelector::RmDupObject`.
///
/// # Safety
/// `handle` and `req` must be non-null.
#[no_mangle]
pub unsafe extern "C" fn nvd_rm_dup_object(
    handle: *mut NvdRmHandle,
    req: *mut RmDupObject,
) -> u32 {
    if handle.is_null() || req.is_null() {
        return NvStatus::INVALID_ARGUMENT.0;
    }
    let r = &mut *req;
    match (*handle).inner.rm_dup_object(r) {
        Ok(()) => r.status,
        Err(e) => err_to_status(&e),
    }
}

/// Issues `NvdSelector::RmShareObject`.
///
/// # Safety
/// `handle` and `req` must be non-null.
#[no_mangle]
pub unsafe extern "C" fn nvd_rm_share_object(
    handle: *mut NvdRmHandle,
    req: *mut RmShareObject,
) -> u32 {
    if handle.is_null() || req.is_null() {
        return NvStatus::INVALID_ARGUMENT.0;
    }
    let r = &mut *req;
    match (*handle).inner.rm_share_object(r) {
        Ok(()) => r.status,
        Err(e) => err_to_status(&e),
    }
}

/// Issues `NvdSelector::AllocOsEvent`.
///
/// # Safety
/// `handle` and `req` must be non-null.
#[no_mangle]
pub unsafe extern "C" fn nvd_rm_alloc_os_event(
    handle: *mut NvdRmHandle,
    req: *mut AllocOsEvent,
) -> u32 {
    if handle.is_null() || req.is_null() {
        return NvStatus::INVALID_ARGUMENT.0;
    }
    let r = &mut *req;
    match (*handle).inner.alloc_os_event(r) {
        Ok(()) => r.status,
        Err(e) => err_to_status(&e),
    }
}

/// Issues `NvdSelector::FreeOsEvent`.
///
/// # Safety
/// `handle` and `req` must be non-null.
#[no_mangle]
pub unsafe extern "C" fn nvd_rm_free_os_event(
    handle: *mut NvdRmHandle,
    req: *mut FreeOsEvent,
) -> u32 {
    if handle.is_null() || req.is_null() {
        return NvStatus::INVALID_ARGUMENT.0;
    }
    let r = &mut *req;
    match (*handle).inner.free_os_event(r) {
        Ok(()) => r.status,
        Err(e) => err_to_status(&e),
    }
}

/// Issues `NvdSelector::RmGetEventData`.
///
/// # Safety
/// `handle` and `req` must be non-null; if `payload_len > 0`, `payload` must be writable.
#[no_mangle]
pub unsafe extern "C" fn nvd_rm_get_event_data(
    handle: *mut NvdRmHandle,
    req: *mut RmGetEventData,
    payload: *mut u8,
    payload_len: usize,
    out_len: *mut usize,
) -> u32 {
    if handle.is_null() || req.is_null() {
        return NvStatus::INVALID_ARGUMENT.0;
    }
    let r = &mut *req;
    let slice = if payload_len == 0 {
        &mut []
    } else if payload.is_null() {
        return NvStatus::INVALID_POINTER.0;
    } else {
        core::slice::from_raw_parts_mut(payload, payload_len)
    };
    match (*handle).inner.rm_get_event_data(r, slice) {
        Ok(n) => {
            if !out_len.is_null() {
                *out_len = n;
            }
            r.status
        }
        Err(e) => err_to_status(&e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_iosurface_rejects_missing_handles_and_mock() {
        // SAFETY: Only null or an exclusively owned mock is passed. No address is dereferenced.
        unsafe {
            let handle = nvd_rm_open_mock();
            assert!(!handle.is_null());
            let import = |h, c, d, m, id| nvd_rm_import_iosurface(h, c, d, m, id, 4096, 0x1000);
            let invalid = NvStatus::INVALID_ARGUMENT.0;
            assert_eq!(import(core::ptr::null_mut(), 1, 2, 3, 4), invalid);
            assert_eq!(import(handle, 0, 2, 3, 4), invalid);
            assert_eq!(import(handle, 1, 0, 3, 4), invalid);
            assert_eq!(import(handle, 1, 2, 0, 4), invalid);
            assert_eq!(import(handle, 1, 2, 3, 0), invalid);
            assert_eq!(import(handle, 1, 2, 3, 4), NvStatus::NOT_SUPPORTED.0);
            nvd_rm_close(handle);
        }
    }
}
