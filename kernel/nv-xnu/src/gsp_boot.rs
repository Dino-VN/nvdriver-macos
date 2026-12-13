use alloc::vec::Vec;
use nv_core::gpu::chip_arch::NV_PMC_BOOT_0;
use nv_core::gpu::ga10x_gsp::{self as wire, FbLayout, GSP_PAGE, StaticInfo, function};
use nv_core::gpu::gsp_boot::{
    GspFirmwareChipFamily, GspFwWprMeta, GspRadix3Layout, PageRun, riscv_reg, tu102_is_debug_mode,
    verify_frts_wpr2,
};
use nv_core::gpu::gsp_image::GspFwRelease;
use nv_core::gpu::gsp_rpc::{
    FREE_PAYLOAD_BYTES, FreePayload, RM_ALLOC_HEADER_BYTES, RM_CONTROL_HEADER_BYTES, RmAllocHeader,
    RmControlHeader,
};
use nv_core::gpu::gsp_ucode::{booters_for, bootloader_for};
use nv_core::gpu::registers::RegisterIo;
use nv_core_abi::NvStatus;

use crate::fw::{self, Booter, Firmware, invalid_data, workspace};
use crate::gpu_rm;
use crate::gpu_vm::{COPY_SERVER_PDES, VmIo};
use crate::gsp_queue::GspQueue;
use crate::hal_dma::{BootDma, DMA_BITS, DmaPool, IMAGE_CHUNK_BYTES, Region, ScatterMemory};
use crate::hal_mmio::read_control;
use crate::hal_pci::{self, PCI_MASTER, PciIo, Probe};
use crate::hal_time::{Clock, poll};
use crate::rm_dispatch::FirmwareControl;
use crate::tu106::{GSP, SEC2, Tu106};

const FAMILY: GspFirmwareChipFamily = GspFirmwareChipFamily::Tu10x;
const RELEASE: GspFwRelease = GspFwRelease::V580_178_04;
pub(crate) const GOP_END: u64 = 16 << 20;

// reference/nvdriver/src/nvidia/kernel/ga10x_gsp.rs: init, setup_sysmem_flush, unload.
pub(crate) const SYSMEM_FLUSH: u32 = 0x10_0c10;
const PFB_LOCAL_MEMORY_RANGE: u32 = 0x10_0ce0;
const VGA_WORKSPACE: u32 = 0x62_5f04;
const FWSEC_SB_STATUS: u32 = 0x1454;
const INIT_DONE_TIMEOUT_MS: u32 = 15_000;
const RPC_TIMEOUT_MS: u32 = 10_000;
const WPR2_HI: u32 = riscv_reg::NV_PFB_PRI_MMU_WPR2_ADDR_HI;
const WPR2_LO: u32 = riscv_reg::NV_PFB_PRI_MMU_WPR2_ADDR_LO;

pub(crate) trait BootIo: RegisterIo + PciIo + Clock {}
impl<T: RegisterIo + PciIo + Clock> BootIo for T {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    Probe,
    Firmware,
    WprLayout,
    DmaStaging,
    SysmemFlush,
    FwsecFrts,
    BooterLoad,
    InitDone,
    StaticInfo,
    Unload,
}

#[derive(Debug)]
pub(crate) struct Failure {
    pub stage: Stage,
    pub status: NvStatus,
    pub cleanup_status: Option<NvStatus>,
    pub quarantined: bool,
}

pub(crate) struct Outcome<I: BootIo, B: BootDma> {
    pub info: Option<StaticInfo>,
    pub session: Option<Session<I, B>>,
}

pub(crate) struct Session<I: BootIo, B: BootDma> {
    pub static_info: StaticInfo,
    gpu_rm: gpu_rm::State,
    pub gpu_bar1_mapped: u64,
    gpu: Tu106<I>,
    dma: DmaPool<B>,
    engine_regions: Vec<(u64, B::Scatter)>,
    image: Vec<B::Scatter>,
    teardown: Option<Teardown>,
    stage: Stage,
    restore_memory: bool,
    master_touched: bool,
    flush_exposed: bool,
    frts_started: bool,
    init_done: bool,
}

struct Teardown {
    queue: GspQueue,
    fwsec_sb: [u8; wire::BL_DMEM_DESC_BYTES],
    booter: Booter,
}

pub(crate) fn bring_up<I: BootIo, B: BootDma>(
    mut io: I,
    backend: B,
    level: u8,
    preserve_gop: bool,
    firmware: &[u8],
) -> Result<Outcome<I, B>, Failure> {
    let fail = |stage, status| Failure {
        stage,
        status,
        cleanup_status: None,
        quarantined: false,
    };
    let probe = hal_pci::probe(&mut io).map_err(|status| fail(Stage::Probe, status))?;
    if level == 0 {
        return Ok(Outcome {
            info: None,
            session: None,
        });
    }
    if level > 9 {
        return Err(fail(Stage::Probe, NvStatus::INVALID_ARGUMENT));
    }

    let mut session = Session {
        static_info: StaticInfo::default(),
        gpu_rm: gpu_rm::State::default(),
        gpu_bar1_mapped: 0,
        gpu: Tu106::new(io, preserve_gop),
        dma: DmaPool::new(backend).map_err(|status| fail(Stage::DmaStaging, status))?,
        engine_regions: Vec::new(),
        image: Vec::new(),
        teardown: None,
        stage: Stage::Probe,
        restore_memory: false,
        master_touched: false,
        flush_exposed: false,
        frts_started: false,
        init_done: false,
    };
    let info = match session.start(probe, firmware) {
        Ok(info) => info,
        Err(status) => {
            let stage = session.stage;
            let cleanup = session.stop();
            return Err(Failure {
                stage,
                status,
                cleanup_status: cleanup.as_ref().err().map(|err| err.status),
                quarantined: cleanup.is_err_and(|err| err.quarantined),
            });
        }
    };
    if level == 9 {
        session.static_info = info;
        Ok(Outcome {
            info: Some(info),
            session: Some(session),
        })
    } else {
        session.stop()?;
        Ok(Outcome {
            info: Some(info),
            session: None,
        })
    }
}

impl<I: BootIo, B: BootDma> FirmwareControl for Session<I, B> {
    #[inline(never)]
    fn control(&mut self, cmd: u32, params: &mut [u8]) -> Result<(), nvd_uapi::NvStatus> {
        self.control_rpc(cmd, params)
            .map_err(|status| nvd_uapi::NvStatus(status.0))
    }

    fn gpu_open(&mut self) -> Result<u32, nvd_uapi::NvStatus> {
        self.with_gpu(|state, io| state.open(io))
            .map_err(|error| nvd_uapi::NvStatus(error.0))
    }
    fn gpu_alloc(
        &mut self,
        client: u32,
        parent: u32,
        object: u32,
        class: u32,
        params: &mut [u8],
    ) -> Result<(), nvd_uapi::NvStatus> {
        self.with_gpu(|state, io| state.allocate(io, client, parent, object, class, params))
            .map_err(|error| nvd_uapi::NvStatus(error.0))
    }
    fn gpu_free(
        &mut self,
        client: u32,
        parent: u32,
        object: u32,
    ) -> Result<(), nvd_uapi::NvStatus> {
        self.with_gpu(|state, io| state.free(io, client, parent, object))
            .map_err(|error| nvd_uapi::NvStatus(error.0))
    }
    fn gpu_channel_control(
        &mut self,
        client: u32,
        object: u32,
        cmd: u32,
        params: &mut [u8],
    ) -> Result<(), nvd_uapi::NvStatus> {
        self.with_gpu(|state, io| state.channel_control(io, client, object, cmd, params))
            .map_err(|error| nvd_uapi::NvStatus(error.0))
    }
    fn gpu_vram_cpu(
        &mut self,
        client: u32,
        object: u32,
        offset: u64,
        bytes: u64,
    ) -> Result<u64, nvd_uapi::NvStatus> {
        let base = self
            .gpu_rm
            .vram_range(client, object, offset, bytes)
            .map_err(|error| nvd_uapi::NvStatus(error.0))?;
        if base
            .checked_add(bytes)
            .is_none_or(|end| end > self.gpu_bar1_mapped)
        {
            return Err(nvd_uapi::NvStatus::NOT_SUPPORTED);
        }
        self.gpu
            .io
            .info()
            .bar1
            .checked_add(base)
            .ok_or(nvd_uapi::NvStatus(nvd_uapi::NvStatus::INVALID_ADDRESS.0))
    }
    fn gpu_map(
        &mut self,
        client: u32,
        space: u32,
        object: u32,
        offset: u64,
        requested: u64,
        bytes: u64,
        pages: &[u64],
        read_only: bool,
    ) -> Result<u64, nvd_uapi::NvStatus> {
        self.with_gpu(|state, io| {
            state.map_with_access(
                io, client, space, object, offset, requested, bytes, pages, read_only,
            )
        })
        .map_err(|error| nvd_uapi::NvStatus(error.0))
    }
    fn gpu_unmap(
        &mut self,
        client: u32,
        space: u32,
        object: u32,
        va: u64,
        bytes: u64,
    ) -> Result<(), nvd_uapi::NvStatus> {
        self.with_gpu(|state, io| state.unmap(io, client, space, object, va, bytes))
            .map_err(|error| nvd_uapi::NvStatus(error.0))
    }
}

impl<I: BootIo, B: BootDma> gpu_rm::Rpc for Session<I, B> {
    fn process_id(&self) -> u32 {
        #[cfg(not(test))]
        {
            crate::ffi::process_id()
        }
        #[cfg(test)]
        {
            1
        }
    }
    fn control(
        &mut self,
        client: u32,
        object: u32,
        cmd: u32,
        params: &mut [u8],
    ) -> Result<(), NvStatus> {
        let status = self.rm_control(client, object, cmd, params, RPC_TIMEOUT_MS)?;
        if status == 0 {
            Ok(())
        } else {
            Err(NvStatus(status))
        }
    }
    fn internal(&mut self, cmd: u32, params: &mut [u8]) -> Result<(), NvStatus> {
        self.control_rpc(cmd, params)
    }
    fn system_alloc(&mut self, bytes: u64) -> Result<u64, NvStatus> {
        self.engine_regions
            .try_reserve(1)
            .map_err(|_| NvStatus::INSUFFICIENT_RESOURCES)?;
        // Like display DMA, keep one prepared descriptor per buffer. Boot's
        // fixed Manager stores its slots inline on the kernel stack during init.
        if bytes == 0 || bytes % GSP_PAGE != 0 {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let memory = self.dma.backend().allocate_contiguous(bytes)?;
        let run = memory.segment(0)?;
        if run.bytes != bytes
            || run.dma == 0
            || run.dma % GSP_PAGE != 0
            || run
                .dma
                .checked_add(bytes)
                .is_none_or(|end| end > 1 << DMA_BITS)
        {
            return Err(NvStatus::INVALID_DATA);
        }
        self.engine_regions.push((run.dma, memory));
        Ok(run.dma)
    }
    fn system_free(&mut self, address: u64) -> Result<(), NvStatus> {
        let at = self
            .engine_regions
            .iter()
            .position(|r| r.0 == address)
            .ok_or(NvStatus(nvd_uapi::NvStatus::INVALID_ADDRESS.0))?;
        // Drop the descriptor only after the caller confirms RM teardown.
        self.engine_regions.swap_remove(at);
        Ok(())
    }
    fn zero_vram(&mut self, base: u64, bytes: u64) -> Result<(), NvStatus> {
        // ga10x_mem.rs::{fill,window}: batch PRAMIN writes in 64 KiB windows,
        // drain posted writes before switching, and restore display's window.
        if base % 4 != 0
            || bytes == 0
            || bytes % 4 != 0
            || base
                .checked_add(bytes)
                .is_none_or(|end| end > self.static_info.fb_length)
        {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let previous = read_control(&mut self.gpu, 0x1700)?;
        let result = (|| {
            let mut cursor = base;
            while cursor < base + bytes {
                let offset = (cursor & 0xffff) as u32;
                let chunk = (0x10000 - u64::from(offset)).min(base + bytes - cursor);
                let window = (cursor >> 16) as u32;
                self.gpu.write32(0x1700, window)?;
                if read_control(&mut self.gpu, 0x1700)? != window {
                    return Err(NvStatus::INVALID_STATE);
                }
                for off in (0..chunk as u32).step_by(4) {
                    self.gpu.write32(0x700000 + offset + off, 0)?;
                }
                if read_control(&mut self.gpu, 0x700000 + offset + chunk as u32 - 4)? != 0 {
                    return Err(NvStatus::INVALID_STATE);
                }
                cursor += chunk;
            }
            Ok(())
        })();
        let restore = self.gpu.write32(0x1700, previous).and_then(|_| {
            if read_control(&mut self.gpu, 0x1700)? == previous {
                Ok(())
            } else {
                Err(NvStatus::INVALID_STATE)
            }
        });
        result.and(restore)?;
        VmIo::flush(self)
    }
    fn alloc(
        &mut self,
        client: u32,
        parent: u32,
        object: u32,
        class: u32,
        params: &mut [u8],
    ) -> Result<(), NvStatus> {
        let status = self.rm_alloc(client, parent, object, class, params, RPC_TIMEOUT_MS)?;
        #[cfg(not(test))]
        if status != 0 {
            crate::ffi::log(format_args!(
                "GPU RM alloc rejected client={client:#x} parent={parent:#x} object={object:#x} class={class:#x} bytes={} status={status:#x}",
                params.len()
            ));
        }
        if status == 0 {
            Ok(())
        } else {
            Err(NvStatus(status))
        }
    }
    fn free(&mut self, client: u32, parent: u32, object: u32) -> Result<(), NvStatus> {
        let status = self.rm_free_object(client, parent, object, RPC_TIMEOUT_MS)?;
        if status == 0 {
            Ok(())
        } else {
            Err(NvStatus(status))
        }
    }
}

impl<I: BootIo, B: BootDma> VmIo for Session<I, B> {
    fn read32(&mut self, phys: u64) -> Result<u32, NvStatus> {
        self.vram_word(phys, None)
    }
    fn write32(&mut self, phys: u64, value: u32) -> Result<(), NvStatus> {
        self.vram_word(phys, Some(value)).map(|_| ())
    }
    fn flush(&mut self) -> Result<(), NvStatus> {
        self.gpu.write32(0x70000, 1)?;
        self.poll_display(100, |io| Ok(read_control(io, 0x70000)? & 3 == 0))
    }
    fn invalidate(&mut self, root: u64) -> Result<(), NvStatus> {
        // reference/nvdriver/src/nvidia/src/gpu/ga10x_gsp.rs:
        // VfTlbInvalidate::VideoPdb, TU106 VF MMU invalidate registers.
        self.poll_display(200, |io| Ok(read_control(io, 0xb830b0)? & (1 << 31) == 0))?;
        self.gpu.write32(0xb830a0, ((root >> 12) as u32) << 4)?;
        self.gpu
            .write32(0xb830a4, ((root >> 40) as u32) & 0xf_ffff)?;
        self.gpu.write32(0xb830b0, 0x8000_0001)?;
        self.poll_display(200, |io| Ok(read_control(io, 0xb830b0)? & (1 << 31) == 0))
    }
    fn copy_server(&mut self, client: u32, object: u32, params: &mut [u8]) -> Result<(), NvStatus> {
        let status = self.rm_control(client, object, COPY_SERVER_PDES, params, RPC_TIMEOUT_MS)?;
        if status == 0 {
            Ok(())
        } else {
            Err(NvStatus(status))
        }
    }
}

impl<I: BootIo, B: BootDma> Session<I, B> {
    pub fn metal_memory_ready(&self) -> bool {
        // reserve() moves heap_base just past the CPU-visible GPU heap.
        self.gpu_rm.ready() && self.gpu_bar1_mapped >= self.static_info.heap_base
    }

    pub fn prepare_gpu_heap(&mut self) -> Result<(), NvStatus> {
        if self.gpu_rm.ready() {
            return Ok(());
        }
        // NVDXnuHal.cpp::platformConsoleInfo validates the EFI surface against
        // BAR1. Keep large or offset boot consoles out of the enlarged heap.
        let mut info = self.static_info;
        if let Some(console) = self.gpu.io.boot_console_info() {
            let end = console
                .bar1_offset
                .checked_add(u64::from(console.row_bytes) * u64::from(console.height))
                .ok_or(NvStatus::INVALID_DATA)?;
            info.heap_base = info.heap_base.max(end);
        }
        self.gpu_rm
            .reserve(&mut info, self.gpu.io.info().bar1_size)?;
        self.static_info = info;
        Ok(())
    }

    pub(crate) fn with_gpu<T>(
        &mut self,
        call: impl FnOnce(&mut gpu_rm::State, &mut Self) -> Result<T, NvStatus>,
    ) -> Result<T, NvStatus> {
        let mut state = core::mem::take(&mut self.gpu_rm);
        let result = call(&mut state, self);
        self.gpu_rm = state;
        result
    }

    fn vram_word(&mut self, phys: u64, value: Option<u32>) -> Result<u32, NvStatus> {
        // ga10x_mem.rs::{window,rd32,wr32}. Preserve PBUS_BAR0_WINDOW so
        // display instance-memory accesses see exactly their previous window.
        if phys % 4 != 0
            || phys
                .checked_add(4)
                .is_none_or(|end| end > self.static_info.fb_length)
        {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let previous = read_control(&mut self.gpu, 0x1700)?;
        self.gpu.write32(0x1700, (phys >> 16) as u32)?;
        let result = (|| {
            if read_control(&mut self.gpu, 0x1700)? != (phys >> 16) as u32 {
                return Err(NvStatus::INVALID_STATE);
            }
            let reg = 0x700000 + (phys as u32 & 0xffff);
            if let Some(value) = value {
                self.gpu.write32(reg, value)?;
            }
            let got = self.gpu.read32(reg)?;
            if value.is_some_and(|expected| expected != got) {
                return Err(NvStatus::INVALID_STATE);
            }
            Ok(got)
        })();
        let restore = self.gpu.write32(0x1700, previous).and_then(|_| {
            if read_control(&mut self.gpu, 0x1700)? == previous {
                Ok(())
            } else {
                Err(NvStatus::INVALID_STATE)
            }
        });
        result.and_then(|value| restore.map(|_| value))
    }
    fn control_rpc(&mut self, cmd: u32, params: &mut [u8]) -> Result<(), NvStatus> {
        // reference/nvdriver/src/nvidia/kernel/ga10x.rs: rm_control_in_scratch
        // and hwmon. The internal handles are provided by GET_GSP_STATIC_INFO.
        let client = self.static_info.client;
        let object = self.static_info.subdevice;
        let status = self.rm_control(client, object, cmd, params, RPC_TIMEOUT_MS)?;
        if status == 0 {
            Ok(())
        } else {
            Err(NvStatus(status))
        }
    }

    pub fn rm_control(
        &mut self,
        client: u32,
        object: u32,
        cmd: u32,
        params: &mut [u8],
        timeout_ms: u32,
    ) -> Result<u32, NvStatus> {
        if !self.init_done || client == 0 || object == 0 {
            return Err(NvStatus::NOT_SUPPORTED);
        }
        if params.len() > wire::MAX_RPC_PAYLOAD - RM_CONTROL_HEADER_BYTES {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let header = RmControlHeader {
            client,
            object,
            cmd,
            status: 0,
            params_size: params.len() as u32,
        };
        let mut payload = workspace(RM_CONTROL_HEADER_BYTES + params.len())?;
        header
            .encode(params, &mut payload)
            .map_err(|_| NvStatus::INVALID_DATA)?;
        let (rpc_status, reply) = self.rm_rpc(function::GSP_RM_CONTROL, &payload, timeout_ms)?;
        // Retry results such as NV_ERR_NOT_READY can carry in-place fields.
        if let Ok((response, bytes)) = RmControlHeader::decode(reply) {
            if response.client == client
                && response.object == object
                && response.cmd == cmd
                && bytes.len() == params.len()
            {
                params.copy_from_slice(bytes);
                return Ok(if rpc_status != 0 {
                    rpc_status
                } else {
                    response.status
                });
            }
            if rpc_status == 0 && response.status != 0 {
                return Ok(response.status);
            }
        }
        if rpc_status != 0 {
            return Ok(rpc_status);
        }
        Err(NvStatus::INVALID_DATA)
    }

    pub fn rm_alloc(
        &mut self,
        client: u32,
        parent: u32,
        object: u32,
        class: u32,
        params: &mut [u8],
        timeout_ms: u32,
    ) -> Result<u32, NvStatus> {
        if params.len() > wire::MAX_RPC_PAYLOAD - RM_ALLOC_HEADER_BYTES {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        // R580 uses GSP_RM_ALLOC for RM objects, including the display root.
        // reference/nvdriver/src/nvidia/kernel/ga10x.rs:rm_alloc.
        let mut payload = workspace(RM_ALLOC_HEADER_BYTES + params.len())?;
        RmAllocHeader {
            client,
            parent,
            object,
            class,
            status: 0,
            params_size: params.len() as u32,
        }
        .encode(params, &mut payload)
        .map_err(|_| NvStatus::INVALID_DATA)?;
        let (status, reply) = self.rm_rpc(function::GSP_RM_ALLOC, &payload, timeout_ms)?;
        if status != 0 {
            return Ok(status);
        }
        if let Ok((_, bytes)) = RmAllocHeader::decode(reply)
            && bytes.len() == params.len()
        {
            params.copy_from_slice(bytes);
        }
        wire::rd32(reply, 0x10).map_err(invalid_data)
    }

    pub fn rm_free_root(&mut self, client: u32, timeout_ms: u32) -> Result<u32, NvStatus> {
        self.rm_free_object(client, 0, client, timeout_ms)
    }

    fn rm_free_object(
        &mut self,
        client: u32,
        parent: u32,
        object: u32,
        timeout_ms: u32,
    ) -> Result<u32, NvStatus> {
        let mut payload = [0; FREE_PAYLOAD_BYTES];
        FreePayload {
            client,
            parent,
            object,
            status: 0,
        }
        .encode(&mut payload)
        .map_err(|_| NvStatus::INVALID_DATA)?;
        let (status, reply) = self.rm_rpc(function::FREE, &payload, timeout_ms)?;
        if status != 0 {
            return Ok(status);
        }
        wire::rd32(reply, 0x0c).map_err(invalid_data)
    }

    fn rm_rpc(
        &mut self,
        op: u32,
        payload: &[u8],
        timeout_ms: u32,
    ) -> Result<(u32, &[u8]), NvStatus> {
        if !self.init_done {
            return Err(NvStatus::INVALID_STATE);
        }
        let queue = &mut self.teardown.as_mut().ok_or(NvStatus::INVALID_STATE)?.queue;
        let seq = queue.send(&self.dma, &mut self.gpu, op, payload)?;
        queue.wait_reply(&self.dma, &mut self.gpu, op, Some(seq), timeout_ms)
    }

    pub fn dma_backend(&self) -> &B {
        self.dma.backend()
    }

    pub fn bar0(&mut self) -> &mut Tu106<I> {
        &mut self.gpu
    }

    pub fn poll_display(
        &mut self,
        timeout_ms: u32,
        mut ready: impl FnMut(&mut Tu106<I>) -> Result<bool, NvStatus>,
    ) -> Result<(), NvStatus> {
        let queue = &mut self.teardown.as_mut().ok_or(NvStatus::INVALID_STATE)?.queue;
        poll(&mut self.gpu, timeout_ms, false, |gpu| {
            queue.service_events(&self.dma, gpu)?;
            ready(gpu)
        })
    }

    #[inline(never)]
    fn start(&mut self, probe: Probe, file: &[u8]) -> Result<StaticInfo, NvStatus> {
        let boot = match probe.boot {
            Some(boot) => boot,
            None => {
                self.restore_memory = true;
                self.gpu.io.memory_enable(true)?;
                self.gpu.io.map_bar0()?;
                hal_pci::identify(&mut self.gpu)?
            }
        };
        self.require_wpr2_clear()?;
        if tu102_is_debug_mode(&mut self.gpu)? {
            return Err(NvStatus::NOT_SUPPORTED);
        }

        self.stage = Stage::Firmware;
        let firmware = Firmware::parse(file, boot)?;
        let rom = fw::read_vbios(&mut self.gpu.io)?;
        let (vbios, _) = wire::find_fwsec_for_family(&rom, FAMILY).map_err(invalid_data)?;
        let fwsec = wire::parse_fwsec_v2(&rom, &vbios).map_err(invalid_data)?;
        let bootloader = bootloader_for(FAMILY).ok_or(NvStatus::NOT_SUPPORTED)?;
        let (load, unload) = booters_for(FAMILY, RELEASE).ok_or(NvStatus::NOT_SUPPORTED)?;
        let booter_load = Booter::prepare(load)?;
        let booter_unload = Booter::prepare(unload)?;

        self.stage = Stage::WprLayout;
        let fb_mb =
            wire::local_memory_range_mb(read_control(&mut self.gpu, PFB_LOCAL_MEMORY_RANGE)?);
        let vga = read_control(&mut self.gpu, VGA_WORKSPACE)?;
        let mut layout = wire::fb_layout(fb_mb, vga).map_err(invalid_data)?;
        layout
            .place_wpr2(
                bootloader.image.len() as u64,
                firmware.image.len() as u64,
                true,
            )
            .map_err(invalid_data)?;
        if self.gpu.preserve_gop && layout.nonwpr_addr < GOP_END {
            return Err(NvStatus::INVALID_DATA);
        }

        self.stage = Stage::DmaStaging;
        let frts = fw::stage_fwsec(
            &mut self.dma,
            &rom,
            &fwsec,
            wire::FWSEC_CMD_FRTS,
            layout.frts_addr,
        )?;
        let sb = fw::stage_fwsec(
            &mut self.dma,
            &rom,
            &fwsec,
            wire::FWSEC_CMD_SB,
            layout.frts_addr,
        )?;
        drop(rom);
        let wpr_meta = self.stage_image(&firmware, &layout)?;
        let flush = self.dma.allocate(GSP_PAGE)?;
        let (libos, mut queue) = self.stage_libos()?;
        self.gpu.libos_args = libos.address;
        self.stage_initial_rpcs(&mut queue, probe)?;
        self.teardown = Some(Teardown {
            queue,
            fwsec_sb: sb,
            booter: booter_unload,
        });

        self.stage = Stage::SysmemFlush;
        self.require_wpr2_clear()?;
        self.setup_sysmem_flush(flush, probe.command)?;
        GspQueue::notify(&self.dma, &mut self.gpu)?;
        self.stage = Stage::FwsecFrts;
        self.frts_started = true;
        self.gpu.fwsec(&frts)?;
        verify_frts_wpr2(&mut self.gpu, layout.frts_addr, true)?;

        self.stage = Stage::BooterLoad;
        self.gpu.handoff(&booter_load, wpr_meta.address)?;

        self.stage = Stage::InitDone;
        let queue = &mut self.teardown.as_mut().ok_or(NvStatus::INVALID_STATE)?.queue;
        queue.wait(
            &self.dma,
            &mut self.gpu,
            function::EVENT_GSP_INIT_DONE,
            None,
            INIT_DONE_TIMEOUT_MS,
        )?;
        self.init_done = true;

        self.stage = Stage::StaticInfo;
        let request = workspace(wire::static_info::BYTES)?;
        let seq = queue.send(
            &self.dma,
            &mut self.gpu,
            function::GET_GSP_STATIC_INFO,
            &request,
        )?;
        let reply = queue.wait(
            &self.dma,
            &mut self.gpu,
            function::GET_GSP_STATIC_INFO,
            Some(seq),
            RPC_TIMEOUT_MS,
        )?;
        let mut info = wire::parse_static_info(reply).map_err(invalid_data)?;
        if self.gpu.preserve_gop {
            info.heap_base = info.heap_base.max(GOP_END);
        }
        info.heap_limit = info.heap_limit.min(layout.nonwpr_addr - 1);
        if info.heap_limit <= info.heap_base {
            return Err(NvStatus::INVALID_DATA);
        }
        Ok(info)
    }

    fn require_wpr2_clear(&mut self) -> Result<(), NvStatus> {
        if read_control(&mut self.gpu, WPR2_HI)? >> 4 != 0 {
            return Err(NvStatus::STATE_IN_USE);
        }
        Ok(())
    }

    fn setup_sysmem_flush(&mut self, flush: Region, command: u16) -> Result<(), NvStatus> {
        if flush.address == 0 || flush.address >> DMA_BITS != 0 || flush.address & 0xff != 0 {
            return Err(NvStatus::INVALID_DATA);
        }
        self.master_touched = true;
        if command & PCI_MASTER != 0 {
            self.gpu.io.bus_master(false)?;
        }
        self.dma.backend().fence();
        self.flush_exposed = true;
        let value = (flush.address >> 8) as u32;
        self.gpu.write32(SYSMEM_FLUSH, value)?;
        if self.gpu.read32(SYSMEM_FLUSH)? != value {
            return Err(NvStatus::INVALID_STATE);
        }
        self.gpu.io.bus_master(true)
    }

    #[inline(never)]
    fn stage_image(
        &mut self,
        firmware: &Firmware<'_>,
        layout: &FbLayout,
    ) -> Result<Region, NvStatus> {
        let boot = bootloader_for(FAMILY).ok_or(NvStatus::NOT_SUPPORTED)?;
        let boot_dma = self.dma.stage(boot.image)?;
        let sig_dma = self.dma.stage(firmware.signature)?;
        let image_len = firmware.image.len() as u64;
        let radix = GspRadix3Layout::compute(image_len).ok_or(NvStatus::INVALID_DATA)?;
        let mut runs = Vec::new();
        runs.try_reserve_exact(radix.num_pages as usize)
            .map_err(|_| NvStatus::INSUFFICIENT_RESOURCES)?;
        let chunks = firmware.image.chunks(IMAGE_CHUNK_BYTES as usize);
        self.image
            .try_reserve_exact(chunks.len())
            .map_err(|_| NvStatus::INSUFFICIENT_RESOURCES)?;
        for chunk in chunks {
            let bytes = (chunk.len() as u64).next_multiple_of(GSP_PAGE);
            let memory = self.dma.backend().allocate_scatter(bytes)?;
            memory.write(0, chunk)?;
            let mut offset = 0;
            while offset < bytes {
                let run = memory.segment(offset)?;
                if run.bytes == 0
                    || run.bytes > bytes - offset
                    || run.bytes % GSP_PAGE != 0
                    || run.dma == 0
                    || run.dma % GSP_PAGE != 0
                    || run
                        .dma
                        .checked_add(run.bytes)
                        .is_none_or(|end| end > 1 << DMA_BITS)
                {
                    return Err(NvStatus::INVALID_DATA);
                }
                offset += run.bytes;
                runs.push(PageRun::new(run.dma, run.bytes));
            }
            self.image.push(memory);
        }
        let tables = self.dma.allocate(radix.pt_bytes)?;
        let mut page = workspace(GSP_PAGE as usize)?;
        for level in 0..3 {
            for index in 0..radix.level_pages(level) {
                radix
                    .pte_page_paged(level, index, tables.address, &runs, &mut page)
                    .ok_or(NvStatus::INVALID_DATA)?;
                self.dma
                    .write(tables, radix.level_offset(level) + index * GSP_PAGE, &page)?;
            }
        }
        let mut meta = GspFwWprMeta::zeroed();
        layout.fill_wpr_meta(
            &mut meta,
            tables.address,
            image_len,
            boot_dma.address,
            layout.boot_size,
            boot.code_offset.into(),
            boot.data_offset.into(),
            boot.manifest_offset.into(),
            sig_dma.address,
            (firmware.signature.len() as u64).next_multiple_of(256),
        );
        meta.write_le_bytes(&mut page)
            .ok_or(NvStatus::INVALID_DATA)?;
        self.dma.stage(&page[..256])
    }

    fn stage_libos(&mut self) -> Result<(Region, GspQueue), NvStatus> {
        let mut args = workspace(GSP_PAGE as usize)?;
        let mut ptes = [0; (wire::LIBOS_LOG_BYTES / GSP_PAGE * 8 + 8) as usize];
        for (i, name) in [b"LOGINIT".as_slice(), b"LOGRM"].into_iter().enumerate() {
            let log = self.dma.allocate(wire::LIBOS_LOG_BYTES)?;
            wire::write_libos_arg(
                &mut args,
                i,
                wire::libos_id8(name),
                log.address,
                wire::LIBOS_LOG_BYTES,
            )
            .map_err(invalid_data)?;
            wire::write_log_ptes(&mut ptes, log.address, wire::LIBOS_LOG_BYTES)
                .map_err(invalid_data)?;
            self.dma.write(log, 0, &ptes)?;
        }
        let rmargs = self.dma.allocate(GSP_PAGE)?;
        wire::write_libos_arg(
            &mut args,
            2,
            wire::libos_id8(b"RMARGS"),
            rmargs.address,
            GSP_PAGE,
        )
        .map_err(invalid_data)?;
        let libos = self.dma.stage(&args)?;
        Ok((libos, GspQueue::stage(&mut self.dma, rmargs)?))
    }

    fn stage_initial_rpcs(&mut self, queue: &mut GspQueue, probe: Probe) -> Result<(), NvStatus> {
        let mut payload = workspace(wire::SYSTEM_INFO_BYTES)?;
        let sysinfo = hal_pci::system_info(&mut self.gpu.io, probe);
        wire::write_system_info(&mut payload, &sysinfo).map_err(invalid_data)?;
        // ga10x_adapter.c: nv_rs_ga10x_fill_acpi_sysinfo, bIsPrimary. This target
        // has a single primary GPU and uses its firmware framebuffer.
        payload[0x380] = u8::from(self.gpu.preserve_gop);
        queue.push(&self.dma, function::GSP_SET_SYSTEM_INFO, &payload)?;
        let bytes = wire::write_registry(&mut payload).map_err(invalid_data)?;
        queue.push(&self.dma, function::SET_REGISTRY, &payload[..bytes])?;
        Ok(())
    }

    fn stop_firmware(&mut self) -> Result<(), NvStatus> {
        read_control(&mut self.gpu, NV_PMC_BOOT_0)?;
        let teardown = self.teardown.as_mut().ok_or(NvStatus::INVALID_STATE)?;
        let mut result = Ok(());
        if self.init_done {
            // reference/nvdriver/src/nvidia/kernel/ga10x_gsp.rs: unload sends
            // rpc_unloading_guest_driver_v1F_07 and checks the suspend mailbox.
            result = (|| {
                let function = function::UNLOADING_GUEST_DRIVER;
                let seq = teardown
                    .queue
                    .send(&self.dma, &mut self.gpu, function, &[0; 8])?;
                teardown.queue.wait(
                    &self.dma,
                    &mut self.gpu,
                    function,
                    Some(seq),
                    RPC_TIMEOUT_MS,
                )?;
                Ok(())
            })();
            result = result.and(poll(&mut self.gpu, 2_000, false, Tu106::suspended));
        }

        let wpr = (|| {
            if read_control(&mut self.gpu, WPR2_HI)? >> 4 == 0 {
                return Ok(());
            }
            let sb = self.gpu.fwsec(&teardown.fwsec_sb).and_then(|()| {
                let status = read_control(&mut self.gpu, FWSEC_SB_STATUS)? & 0xffff;
                if status == 0 {
                    Ok(())
                } else {
                    Err(NvStatus(status))
                }
            });
            if sb.is_err() {
                self.gpu.reset(GSP)?;
            }
            let status = self.gpu.run_booter(&teardown.booter, 0xff, 0xff)?;
            let lo = read_control(&mut self.gpu, WPR2_LO)?;
            let hi = read_control(&mut self.gpu, WPR2_HI)?;
            sb.and(match wire::classify_booter_unload(status, lo, hi) {
                wire::BooterUnloadOutcome::Clean => Ok(()),
                wire::BooterUnloadOutcome::MailboxError(code) => Err(NvStatus(code)),
                wire::BooterUnloadOutcome::Wpr2StillUp { .. } => Err(NvStatus::INVALID_STATE),
            })
        })();
        result
            .and(wpr)
            .and(self.gpu.reset(GSP))
            .and(self.gpu.reset(SEC2))
    }

    #[inline(never)]
    pub fn stop(mut self) -> Result<(), Failure> {
        let mut status = Ok(());
        if self.frts_started {
            status = self.stop_firmware();
        }
        if self.master_touched {
            status = status.and(self.gpu.io.bus_master(false));
        }
        if self.flush_exposed && status.is_ok() {
            status = self.gpu.write32(SYSMEM_FLUSH, 0).and_then(|()| {
                if read_control(&mut self.gpu, SYSMEM_FLUSH)? == 0 {
                    Ok(())
                } else {
                    Err(NvStatus::INVALID_STATE)
                }
            });
        }
        let quarantined = self.flush_exposed && status.is_err();
        if quarantined {
            self.dma.backend().quarantine();
            for (_, memory) in &self.engine_regions {
                memory.quarantine();
            }
            for memory in &self.image {
                memory.quarantine();
            }
        } else {
            status = status.and(self.dma.release());
        }
        if self.restore_memory {
            status = status.and(self.gpu.io.memory_enable(false));
        }
        status.map_err(|status| Failure {
            stage: Stage::Unload,
            status,
            cleanup_status: None,
            quarantined,
        })
    }
}
