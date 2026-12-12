//! Global kernel heap allocator backed by XNU IOKit C shims (`IOMallocZero`/`IOFree`
//! and `IOMallocAligned`/`IOFreeAligned`).

use alloc::alloc::alloc;
use alloc::boxed::Box;
#[cfg(not(test))]
use core::alloc::GlobalAlloc;
use core::alloc::Layout;
use core::ptr::NonNull;

// SAFETY: These signatures match the IOKit memory shims in nvd_rust.h.
#[cfg(not(test))]
unsafe extern "C" {
    fn nvd_xnu_alloc_zero(size: usize, align: usize) -> *mut u8;
    fn nvd_xnu_free(ptr: *mut u8, size: usize, align: usize);
}

#[cfg(not(test))]
struct XnuAllocator;

#[cfg(not(test))]
#[global_allocator]
static ALLOCATOR: XnuAllocator = XnuAllocator;

// SAFETY: `nvd_xnu_alloc_zero` returns either null or a unique, zero-initialized
// kernel heap block of at least `layout.size()` bytes aligned to `layout.align()`
// (dispatched to `IOMallocZero` for align <= 1 and `IOMallocAligned` + zero-fill
// for align > 1). `nvd_xnu_free` mirrors the same dispatch on `(size, align)` so
// every non-zero allocation is freed with its matching IOKit free routine.
#[cfg(not(test))]
unsafe impl GlobalAlloc for XnuAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() == 0 {
            return core::ptr::without_provenance_mut(layout.align());
        }
        // SAFETY: `layout.size() > 0` and `layout.align()` is a power of two
        // guaranteed by `core::alloc::Layout`.
        unsafe { nvd_xnu_alloc_zero(layout.size(), layout.align()) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // `nvd_xnu_alloc_zero` already guarantees zero-initialized memory.
        // SAFETY: Same preconditions as `alloc`.
        unsafe { self.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if layout.size() == 0 || ptr.is_null() {
            return;
        }
        // SAFETY: `ptr` was returned by `alloc`/`alloc_zeroed` with the same
        // `layout`, so `(ptr, layout.size(), layout.align())` matches the
        // original XNU allocation.
        unsafe { nvd_xnu_free(ptr, layout.size(), layout.align()) }
    }
}

#[inline(never)]
pub(crate) fn try_box<T>(value: T) -> Option<Box<T>> {
    let layout = Layout::new::<T>();
    if layout.size() == 0 {
        return Some(Box::new(value));
    }
    // SAFETY: The layout is nonzero and comes from T. The selected global
    // allocator is also used by Box.
    let ptr = NonNull::new(unsafe { alloc(layout) }.cast::<T>())?;
    // SAFETY: ptr is aligned, uniquely owned, and allocated for T. Initialize
    // it before giving ownership to Box.
    unsafe {
        ptr.as_ptr().write(value);
        Some(Box::from_raw(ptr.as_ptr()))
    }
}
