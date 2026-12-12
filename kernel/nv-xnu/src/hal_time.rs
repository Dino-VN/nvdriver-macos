use nv_core_abi::NvStatus;

pub(crate) trait Clock {
    fn now_ns(&self) -> u64;
    fn busy_us(&mut self, us: u32);
    fn sleep_ms(&mut self, ms: u32);
}

pub(crate) fn poll<T: Clock>(
    io: &mut T,
    timeout_ms: u32,
    busy: bool,
    mut ready: impl FnMut(&mut T) -> Result<bool, NvStatus>,
) -> Result<(), NvStatus> {
    let deadline = io
        .now_ns()
        .saturating_add(u64::from(timeout_ms) * 1_000_000);
    loop {
        if ready(io)? {
            return Ok(());
        }
        if io.now_ns() >= deadline {
            return Err(NvStatus::TIMEOUT);
        }
        if busy {
            io.busy_us(10);
        } else {
            io.sleep_ms(1);
        }
    }
}

#[cfg(not(test))]
impl Clock for crate::ffi::XnuIo {
    fn now_ns(&self) -> u64 {
        crate::ffi::now_ns()
    }

    fn busy_us(&mut self, us: u32) {
        crate::ffi::delay_us(us);
    }

    fn sleep_ms(&mut self, ms: u32) {
        crate::ffi::sleep_ms(ms);
    }
}
