use nv_core::gpu::registers::RegisterIo;
use nv_core_abi::NvStatus;

// reference/nvdriver/src/nvidia/kernel/adapter_start.rs: keep PDISP out of MC reset.
const PMC_ENABLE: u32 = 0x200;
pub(crate) const PDISP: u32 = 1 << 30;

// reference/nvdriver/src/nvidia/kernel/adapter_start.rs and the
// 0xbad0ac40 sample in docs/M5I-DESKTOP.md. Restrict the check to
// control words. Arbitrary data read via PRAMIN can contain either tag.
pub(crate) fn control_word(value: u32) -> Result<u32, NvStatus> {
    match value {
        u32::MAX => Err(NvStatus::GPU_IS_LOST),
        0xbad0_0000..=0xbad0_ffff | 0xbadf_0000..=0xbadf_ffff => Err(NvStatus::INVALID_STATE),
        _ => Ok(value),
    }
}

pub(crate) fn read_control(io: &mut impl RegisterIo, offset: u32) -> Result<u32, NvStatus> {
    control_word(io.read32(offset)?)
}

pub(crate) fn preserve_display(
    io: &mut impl RegisterIo,
    offset: u32,
    value: u32,
    preserve_gop: bool,
) -> Result<(), NvStatus> {
    let value = if preserve_gop && offset == PMC_ENABLE {
        (value & !PDISP) | (read_control(io, offset)? & PDISP)
    } else {
        value
    };
    io.write32(offset, value)
}

#[cfg(not(test))]
impl RegisterIo for crate::ffi::XnuIo {
    fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
        self.bar0
            .as_ref()
            .ok_or(NvStatus::INVALID_STATE)?
            .read32(offset.into())
    }

    fn write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
        self.bar0
            .as_mut()
            .ok_or(NvStatus::INVALID_STATE)?
            .write32(offset.into(), value)
    }
}
