use nv_core::gpu::chip_arch::NV_PMC_BOOT_0;
use nv_core::gpu::ga10x_gsp::{self as wire, BL_CTX_DMA};
use nv_core::gpu::gsp_boot::program_libos_boot_args_addr;
use nv_core::gpu::gsp_hs_falcon::LIBOS_INTERRUPT_PROCESSOR_SUSPENDED;
use nv_core::gpu::gsp_sequencer::{REG_SAVE_AREA_LEN, SequencerHost, opcode};
use nv_core::gpu::gsp_ucode::{FALCON_BL_CODE_SIZE, FALCON_BL_START_TAG, FALCON_BL_TU102};
use nv_core::gpu::registers::RegisterIo;
use nv_core_abi::NvStatus;

use crate::fw::Booter;
use crate::hal_mmio::{preserve_display, read_control};
use crate::hal_time::{Clock, poll};

// reference/nvdriver/src/nvidia/kernel/ga10x_gsp.rs: tu_reset, tu_fwsec,
// tu_booter and the CPU sequencer's Turing core operations.
pub(crate) const GSP: u32 = 0x11_0000;
pub(crate) const SEC2: u32 = 0x84_0000;
const MAILBOX0: u32 = 0x040;
const MAILBOX1: u32 = 0x044;
const FALCON_OS: u32 = 0x080;
const FALCON_RM: u32 = 0x084;
const CPUCTL: u32 = 0x100;
const BOOTVEC: u32 = 0x104;
const HWCFG: u32 = 0x108;
const DMACTL: u32 = 0x10c;
const CPUCTL_ALIAS: u32 = 0x130;
const IMEMC: u32 = 0x180;
const IMEMD: u32 = 0x184;
const IMEMT: u32 = 0x188;
const DMEMC: u32 = 0x1c0;
const DMEMD: u32 = 0x1c4;
const ENGINE_RESET: u32 = 0x3c0;
const FBIF_TRANSCFG: u32 = 0x600;
const FBIF_CTL: u32 = 0x624;
const RISCV_STATUS: u32 = 0x1240;
const SECURE_SCRATCH_14: u32 = 0x11_80f8;

pub(crate) struct Tu106<I> {
    pub io: I,
    pub preserve_gop: bool,
    pub libos_args: u64,
    saved: [u32; REG_SAVE_AREA_LEN],
}

impl<I> Tu106<I> {
    pub fn new(io: I, preserve_gop: bool) -> Self {
        Self {
            io,
            preserve_gop,
            libos_args: 0,
            saved: [0; REG_SAVE_AREA_LEN],
        }
    }
}

impl<I: RegisterIo> RegisterIo for Tu106<I> {
    fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
        self.io.read32(offset)
    }

    fn write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
        preserve_display(&mut self.io, offset, value, self.preserve_gop)
    }
}

impl<I: Clock> Clock for Tu106<I> {
    fn now_ns(&self) -> u64 {
        self.io.now_ns()
    }
    fn busy_us(&mut self, us: u32) {
        self.io.busy_us(us);
    }
    fn sleep_ms(&mut self, ms: u32) {
        self.io.sleep_ms(ms);
    }
}

impl<I: RegisterIo + Clock> Tu106<I> {
    fn mask(&mut self, address: u32, mask: u32, bits: u32) -> Result<(), NvStatus> {
        let current = read_control(self, address)?;
        self.write32(address, (current & !mask) | bits)
    }

    pub fn reset(&mut self, base: u32) -> Result<(), NvStatus> {
        for value in [1, 0] {
            self.mask(base + ENGINE_RESET, 1, value)?;
            for _ in 0..10 {
                read_control(self, base + ENGINE_RESET)?;
            }
        }
        poll(self, 20, true, |io| {
            Ok(read_control(io, base + DMACTL)? & 6 == 0)
        })?;
        let boot = read_control(self, NV_PMC_BOOT_0)?;
        self.write32(base + FALCON_RM, boot)
    }

    fn disable_context_requests(&mut self, base: u32) -> Result<(), NvStatus> {
        self.mask(base + FBIF_CTL, 0x80, 0x80)?;
        self.write32(base + DMACTL, 0)
    }

    fn imem(
        &mut self,
        base: u32,
        dest: u32,
        source: &[u8],
        secure: bool,
        tag: u32,
    ) -> Result<(), NvStatus> {
        if dest & 0xff != 0 || !source.len().is_multiple_of(4) {
            return Err(NvStatus::INVALID_DATA);
        }
        self.write32(
            base + IMEMC,
            (dest & 0xfffc) | 1 << 24 | u32::from(secure) << 28,
        )?;
        for (index, word) in source.as_chunks::<4>().0.iter().enumerate() {
            if index % 64 == 0 {
                self.write32(base + IMEMT, ((tag >> 8) + (index / 64) as u32) & 0xffff)?;
            }
            self.write32(base + IMEMD, u32::from_le_bytes(*word))?;
        }
        Ok(())
    }

    fn dmem(&mut self, base: u32, source: &[u8]) -> Result<(), NvStatus> {
        if !source.len().is_multiple_of(4) {
            return Err(NvStatus::INVALID_DATA);
        }
        self.write32(base + DMEMC, 1 << 24)?;
        for word in source.as_chunks::<4>().0 {
            self.write32(base + DMEMD, u32::from_le_bytes(*word))?;
        }
        Ok(())
    }

    fn start_cpu(&mut self, base: u32) -> Result<(), NvStatus> {
        let control = read_control(self, base + CPUCTL)?;
        let register = if control & 0x40 != 0 {
            CPUCTL_ALIAS
        } else {
            CPUCTL
        };
        self.write32(base + register, 2)
    }

    fn wait_halt(&mut self, base: u32) -> Result<(), NvStatus> {
        poll(self, 2_000, false, |io| {
            Ok(read_control(io, base + CPUCTL)? & 0x10 != 0)
        })
    }

    pub fn fwsec(&mut self, dmem: &[u8; wire::BL_DMEM_DESC_BYTES]) -> Result<(), NvStatus> {
        self.reset(GSP)?;
        self.disable_context_requests(GSP)?;
        // FBIF aperture 4 uses coherent system memory and physical transactions.
        self.mask(GSP + FBIF_TRANSCFG + 4 * BL_CTX_DMA, 7, 5)?;
        self.dmem(GSP, dmem)?;
        let imem_blocks = read_control(self, GSP + HWCFG)? & 0x1ff;
        let dest = imem_blocks
            .checked_sub(FALCON_BL_CODE_SIZE / 256)
            .ok_or(NvStatus::INVALID_STATE)?
            << 8;
        let tag = FALCON_BL_START_TAG << 8;
        self.imem(
            GSP,
            dest,
            &FALCON_BL_TU102[..FALCON_BL_CODE_SIZE as usize],
            false,
            tag,
        )?;
        self.write32(GSP + BOOTVEC, tag)?;
        self.start_cpu(GSP)?;
        self.wait_halt(GSP)
    }

    pub fn run_booter(
        &mut self,
        booter: &Booter,
        mailbox0: u32,
        mailbox1: u32,
    ) -> Result<u32, NvStatus> {
        self.reset(SEC2)?;
        self.disable_context_requests(SEC2)?;
        self.imem(
            SEC2,
            0,
            &booter.image[booter.nonsecure.clone()],
            false,
            booter.nonsecure.start as u32,
        )?;
        let secure_dest = booter.nonsecure.len().next_multiple_of(256) as u32;
        self.imem(
            SEC2,
            secure_dest,
            &booter.image[booter.secure.clone()],
            true,
            booter.secure.start as u32,
        )?;
        self.dmem(SEC2, &booter.image[booter.data.clone()])?;
        self.write32(SEC2 + BOOTVEC, 0)?;
        self.write32(SEC2 + MAILBOX0, mailbox0)?;
        self.write32(SEC2 + MAILBOX1, mailbox1)?;
        self.start_cpu(SEC2)?;
        self.wait_halt(SEC2)?;
        read_control(self, SEC2 + MAILBOX0)
    }

    pub fn handoff(&mut self, booter: &Booter, wpr_meta: u64) -> Result<(), NvStatus> {
        self.reset(GSP)?;
        program_libos_boot_args_addr(self, self.libos_args)?;
        let status = self.run_booter(booter, wpr_meta as u32, (wpr_meta >> 32) as u32)?;
        if status != 0 {
            return Err(NvStatus(status));
        }
        self.write32(GSP + FALCON_OS, 0)?;
        if self.riscv_active()? || self.suspended()? {
            Ok(())
        } else {
            Err(NvStatus::INVALID_STATE)
        }
    }

    fn riscv_active(&mut self) -> Result<bool, NvStatus> {
        Ok(read_control(self, GSP + RISCV_STATUS)? & 1 != 0)
    }

    pub fn suspended(&mut self) -> Result<bool, NvStatus> {
        Ok(read_control(self, GSP + MAILBOX0)? == LIBOS_INTERRUPT_PROCESSOR_SUSPENDED)
    }

    fn resume(&mut self) -> Result<(), NvStatus> {
        self.reset(GSP)?;
        program_libos_boot_args_addr(self, self.libos_args)?;
        self.start_cpu(SEC2)?;
        poll(self, 2_000, false, |io| {
            Ok(read_control(io, SECURE_SCRATCH_14)? & 0x0400_0000 != 0)
        })?;
        if read_control(self, SEC2 + MAILBOX0)? != 0 || !self.riscv_active()? {
            return Err(NvStatus::INVALID_STATE);
        }
        Ok(())
    }
}

impl<I: RegisterIo + Clock> SequencerHost for Tu106<I> {
    fn delay_us(&mut self, us: u32) {
        self.busy_us(us.min(10_000));
    }

    fn store_reg(&mut self, index: u32, value: u32) -> Result<(), NvStatus> {
        *self
            .saved
            .get_mut(index as usize)
            .ok_or(NvStatus::INVALID_ARGUMENT)? = value;
        Ok(())
    }

    fn core_op(&mut self, opcode: u32) -> Result<(), NvStatus> {
        match opcode {
            opcode::CORE_RESET => {
                self.reset(GSP)?;
                self.disable_context_requests(GSP)
            }
            opcode::CORE_START => self.start_cpu(GSP),
            opcode::CORE_WAIT_FOR_HALT => self.wait_halt(GSP),
            opcode::CORE_RESUME => self.resume(),
            _ => Err(NvStatus::INVALID_ARGUMENT),
        }
    }
}
