//! Kernel panic handler forwarding formatted Rust panics to XNU (`IOLog` + `panic()`).

use core::fmt::{self, Write};
use core::panic::PanicInfo;

unsafe extern "C" {
    fn nvd_xnu_panic(msg: *const u8) -> !;
}

/// Fixed stack-allocated NUL-terminated buffer so panicking never allocates.
struct PanicBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> PanicBuf<N> {
    const fn new() -> Self {
        Self {
            buf: [0u8; N],
            len: 0,
        }
    }

    fn as_c_ptr(&mut self) -> *const u8 {
        let term = if self.len < N { self.len } else { N - 1 };
        self.buf[term] = 0;
        self.buf.as_ptr()
    }
}

impl<const N: usize> Write for PanicBuf<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let cap = N.saturating_sub(1);
        for &b in s.as_bytes() {
            if self.len >= cap {
                break;
            }
            self.buf[self.len] = if b == 0 { b'?' } else { b };
            self.len += 1;
        }
        Ok(())
    }
}

#[panic_handler]
fn rust_panic(info: &PanicInfo<'_>) -> ! {
    let mut msg = PanicBuf::<256>::new();
    let _ = write!(msg, "NVDCore Rust panic");
    if let Some(loc) = info.location() {
        let _ = write!(msg, " at {}:{}", loc.file(), loc.line());
    }
    let _ = write!(msg, ": {}", info.message());
    let ptr = msg.as_c_ptr();
    // SAFETY: `ptr` points to a valid NUL-terminated C string on the current
    // stack frame, and `nvd_xnu_panic` logs it and invokes XNU `panic()`
    // without returning.
    unsafe { nvd_xnu_panic(ptr) }
}
