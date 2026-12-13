//! TU106's host display resources, serialized with the live GSP session.

use alloc::vec::Vec;
use core::fmt::{self, Write};
use nv_core::gpu::display::display_channels::{regs, unpack_raster_active};
use nv_core::gpu::ga10x_gsp::{StaticInfo, bar1_identity_extent};
use nv_core::gpu::registers::RegisterIo;
use nv_core::rmapi::server::{CLIENT_HANDLE_BASE, CLIENT_INDEX_MASK, RESOURCE_HANDLE_BASE};
use nv_core_abi::NvStatus;
use nv_display::instmem::{Aperture, DmaRange, INSTANCE_BYTES, InstMemIo};
use nv_display::modeset::{
    ActiveDisplay, ActiveRaster, BackendError, BootWindowLayout, Channel, DisplayBackend,
    DisplayError, DisplayMemory, DmaChannel, MemoryUse, RmSession, ScanoutLayout, Stage2,
    SubmitError, VBLANK_LAST_DATA, VBLANK_STATUS_W1C,
};
use nv_display::pushbuf::{CoreRoute, PixelFormat, RING_JUMP_TO_START, RING_PUT_LIMIT};

use crate::fw::workspace;
use crate::gsp_boot::{BootIo, Session};
use crate::hal_dma::{BootDma, ScatterMemory};
use crate::hal_mmio::read_control;
use crate::hal_pci::{PCI_COMMAND, PCI_MEMORY};
use crate::hal_time::Clock;
use crate::tu106::Tu106;

// The R580 display client is private to this GSP session. The local userspace
// RM dispatch never mirrors its client handles to GSP.
pub(crate) const DISPLAY_CLIENT: u32 = CLIENT_HANDLE_BASE | CLIENT_INDEX_MASK;
const RM_TIMEOUT_MS: u32 = 2_000;
const DISPLAY_TIMEOUT_MS: u32 = 250;
const CONNECT_POLL_TIMEOUT_MS: u32 = 250;

// reference/nvdriver/src/nvidia/kernel/ga10x_mem.rs: window and fb_flush.
const BAR0_WINDOW: u32 = 0x1700;
const PRAMIN: u32 = 0x70_0000;
const PRAMIN_BYTES: u64 = 0x10_0000;
const FB_FLUSH: u32 = 0x7_0000;

// R580 tu102/dev_vm.h (NV_VIRTUAL_FUNCTION_FULL_PHYS_OFFSET = 0xb80000),
// reference/nvdriver/src/nvidia/src/gpu/ga10x_gsp.rs:VfTlbInvalidate,
// reference/nvdriver/src/nvidia/src/mmu/bar1_setup.rs:INVALIDATE_ENTRIES.
const VF_MMU_INVALIDATE_PDB: u32 = 0xb8_30a0;
const VF_MMU_INVALIDATE_UPPER_PDB: u32 = 0xb8_30a4;
const VF_MMU_INVALIDATE: u32 = 0xb8_30b0;
const VF_MMU_INVALIDATE_TURING_BAR1: u32 = 0x8000_00c5;
// R580 tu102/dev_vm.h: NV_VIRTUAL_FUNCTION_FULL_PHYS_OFFSET plus
// NV_VIRTUAL_FUNCTION_PRIV_{BIND_STATUS,BAR1_BLOCK,MMU_FAULT_*}.
const VF_BIND_STATUS: u32 = 0xb8_0f50;
const VF_BAR1_BIND_BUSY: u32 = 0x3; // BAR1_PENDING | BAR1_OUTSTANDING
const VF_BAR1_BLOCK: u32 = 0xb8_0f40;
const VF_MMU_FAULT_ADDR_LO: u32 = 0xb8_3080;
const VF_MMU_FAULT_ADDR_HI: u32 = 0xb8_3084;
const VF_MMU_FAULT_INST_LO: u32 = 0xb8_3088;
const VF_MMU_FAULT_INST_HI: u32 = 0xb8_308c;
const VF_MMU_FAULT_INFO: u32 = 0xb8_3090;
const VF_MMU_FAULT_STATUS: u32 = 0xb8_3094;
const BAR1_TLB_TIMEOUT_MS: u32 = 200;
const BAR1_PROBE_ATTEMPTS: u8 = 3;
const MMU_PAGE_BYTES: u64 = 0x1000;
const BAR1_LARGE_PAGE_BYTES: u64 = 2 << 20;
const BAR1_CHECK_PRAMIN_TO_BAR1: u32 = 0x6a10_2b1a;
const BAR1_CHECK_BAR1_TO_PRAMIN: u32 = 0x51de_0ba1;

// Reference ga10x.rs:boot_rm and R580 ctrl2080internal.h.
const WRITE_INSTANCE_MEMORY: u32 = 0x2080_0a49;

// NVIDIA open-gpu-doc manuals/turing/tu102/dev_display_withoffset.ref.txt:
// NV_UDISP_FE_{CORE,SAT}_{PUT,GET} and NV_PDISP_FE_CHNSTATUS_{CORE,WIN}.
const PUT_LOCKED: u32 = 1 << 31;
const RING_POINTER: u32 = 0x0ffc;
const GET: u32 = 4;
const CORE_STATUS: u32 = 0x610630;
const WINDOW0_STATUS: u32 = 0x610664;
// TU102 dev_display_withoffset.ref.txt: STATUS_METHOD_EXEC (31),
// STATUS_WRITE_PENDING (27), STATUS_METHOD_FIFO (25). Do not include
// STATUS_READ_PENDING (26): TU106 Window(0) holds bit 26 set (0x24040100)
// while STATE=IDLE, UPD_STATE=IDLE, and GET==PUT.
const DMA_BUSY: u32 = (1 << 31) | (1 << 27) | (1 << 25);
const STG1_EXCEPTION: u32 = 8;
const WIN_UPDATE_EXCEPTION: u32 = 0xb00;
const CORE_IDLE: u32 = 0x000b_0000;
const WINDOW_IDLE: u32 = 0x0004_0100;

// TU102 dev_display_withoffset.ref.txt: FE_EVT_STAT_CTRL_DISP and RG_DPCA.
// RG_DPCA contains the frame counter (31:16) and scanline (15:0).
#[cfg(not(test))]
const CTRL_DISP_EVENTS: u32 = 0x611860;
const RG_DPCA: u32 = 0x616330;
const RG_STATUS: u32 = 0x616314;
const RG_HEAD_STRIDE: u32 = regs::NV_PDISP_RG_RASTER_ACTIVE_STRIDE;

// TU102 dev_display_withoffset.ref.txt: UDISP_FE_CHN_ARMED_BASEADR_CORE/WIN.
const CORE_ARMED: u32 = 0x688000;
const WINDOW_ARMED_OFFSET: u32 = 0x800;

#[derive(Default)]
struct DiagnosticLog(Vec<u8>);

impl Write for DiagnosticLog {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        const LIMIT: usize = 16 * 1024;
        let bytes = &text.as_bytes()[..text.len().min(LIMIT - self.0.len())];
        self.0.try_reserve(bytes.len()).map_err(|_| fmt::Error)?;
        self.0.extend_from_slice(bytes);
        Ok(())
    }
}

pub(crate) trait DisplayBuffer: ScatterMemory {
    fn address(&self) -> u64;
    fn physical_address(&self) -> Result<u64, NvStatus>;
}

pub(crate) trait DisplayDma: BootDma {
    type Buffer: DisplayBuffer;

    fn allocate_display(&self, bytes: u64, alignment: u64) -> Result<Self::Buffer, NvStatus>;
}

#[derive(Debug)]
pub(crate) enum StartError {
    Bar1(NvStatus),
    InstanceMemory(NvStatus),
    RegisterInstanceMemory(NvStatus),
    Quiesce(NvStatus),
    Rm(DisplayError),
}

impl core::fmt::Display for StartError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Bar1(status) => write!(f, "validate BAR1 framebuffer mapping ({:#x})", status.0),
            Self::InstanceMemory(status) => {
                write!(f, "initialize display instance memory ({:#x})", status.0)
            }
            Self::RegisterInstanceMemory(status) => {
                write!(f, "register display instance memory ({:#x})", status.0)
            }
            Self::Quiesce(status) => {
                write!(f, "quiesce previous display session ({:#x})", status.0)
            }
            Self::Rm(DisplayError::Allocation { class, error }) => {
                write!(f, "allocate RM class {class:#x} ({:#x})", error.0)
            }
            Self::Rm(DisplayError::Control { command, error }) => {
                write!(f, "RM control {command:#x} transport ({:#x})", error.0)
            }
            Self::Rm(DisplayError::Rm { command, status }) => {
                write!(f, "RM control {command:#x} ({status:#x})")
            }
            Self::Rm(DisplayError::Submit {
                channel,
                error: SubmitError::BeforePut(status),
            }) => {
                write!(f, "{channel:?} pushbuffer before PUT ({:#x})", status.0)
            }
            Self::Rm(DisplayError::Submit {
                channel,
                error: SubmitError::CompletionUnknown(status),
            }) => {
                write!(f, "{channel:?} completion after PUT ({:#x})", status.0)
            }
            Self::Rm(error) => write!(f, "{error:x?}"),
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DisplayInfo {
    pub base_addr: u64,
    pub bytes: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub refresh_millihz: u32,
    pub display_id: u32,
    pub edid_bytes: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DisplayModeInfo {
    pub pixel_clock_hz: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub refresh_millihz: u32,
    pub h_blank: u32,
    pub h_sync_offset: u32,
    pub h_sync_width: u32,
    pub v_blank: u32,
    pub v_sync_offset: u32,
    pub v_sync_width: u32,
    pub flags: u32,
}

pub(crate) struct DisplaySession<M: DisplayBuffer> {
    root_allocated: bool,
    instance: u64,
    vram_top: u64,
    bar1_phys: u64,
    bar1_mapped: u64,
    bar1_pt_floor: u64,
    instance_registered: bool,
    buffers: Vec<(DisplayMemory, M)>,
    stage: Option<Stage2>,
    window_index: u8,
    connected: u32,
    candidate: Option<u32>,
    connection_poll_stopped: bool,
    diagnostics: DiagnosticLog,
}

#[derive(Debug)]
pub(crate) enum Hotplug {
    Unchanged,
    Disconnected,
    Ready,
    Failed(StartError),
    ProbeFailed(DisplayError),
    Stopped,
}

impl<M: DisplayBuffer> DisplaySession<M> {
    pub fn new() -> Self {
        Self {
            root_allocated: false,
            instance: 0,
            vram_top: 0,
            bar1_phys: 0,
            bar1_mapped: 0,
            bar1_pt_floor: 0,
            instance_registered: false,
            buffers: Vec::new(),
            stage: None,
            window_index: 0,
            connected: 0,
            candidate: None,
            connection_poll_stopped: false,
            diagnostics: DiagnosticLog::default(),
        }
    }

    pub fn diagnostics(&self) -> &[u8] {
        &self.diagnostics.0
    }

    // Retain probe details for NVDDisplayDiagnostics without writing to the
    // GOP console while the replacement BAR1 root remains unverified.
    fn buffer_diagnostic(&mut self, args: fmt::Arguments<'_>) {
        let _ = self.diagnostics.write_fmt(args);
        let _ = self.diagnostics.write_char('\n');
    }

    fn record_diagnostic(&mut self, args: fmt::Arguments<'_>) {
        self.buffer_diagnostic(args);
        #[cfg(not(test))]
        crate::ffi::log(args);
    }

    pub fn start<I: BootIo, B: DisplayDma<Buffer = M>>(
        &mut self,
        gsp: &mut Session<I, B>,
    ) -> Result<(), StartError> {
        self.diagnostics.0.clear();
        let result = self.start_session(gsp);
        match &result {
            Ok(()) => {
                if let Some(active) = self.active() {
                    let display_id = active.display_id;
                    let protocol = active.protocol;
                    let width = active.timing.horizontal.active;
                    let height = active.timing.vertical.active;
                    let refresh = active.timing.refresh_millihz().unwrap_or(0);
                    let pitch = active.pitch_bytes;
                    let base = active.buffers[active.front_buffer].range.base;
                    self.record_diagnostic(format_args!(
                        "Stage 2 display ready connector={display_id:#x} {protocol:?} {width}x{height} refresh={refresh} mHz pitch={pitch} vram={base:#x}"
                    ));
                }
            }
            Err(error) => {
                self.record_diagnostic(format_args!("Stage 2 display failed at {error}"));
            }
        }
        result
    }

    #[inline(never)]
    fn start_session<I: BootIo, B: DisplayDma<Buffer = M>>(
        &mut self,
        gsp: &mut Session<I, B>,
    ) -> Result<(), StartError> {
        // R580's GET_GSP_STATIC_INFO exposes the region available to CPU-RM.
        // Reserve a single aligned block at its top, like ga10x_mem.rs:init.
        // The existing GSP boot path excludes the GOP reservation below it.
        self.instance = reserve_instance(gsp.static_info).map_err(StartError::InstanceMemory)?;
        self.vram_top = if self.bar1_pt_floor != 0 {
            self.bar1_pt_floor
        } else {
            self.instance
        };
        let mut backend = Backend {
            gsp,
            display: self,
            next_handle: RESOURCE_HANDLE_BASE,
            control_timeout_ms: RM_TIMEOUT_MS,
            #[cfg(not(test))]
            core_raster_before_put: None,
        };
        // Restore CPU BAR1 1:1 VRAM visibility under GSP-RM's BAR1 root so
        // WindowServer writes to .Display_boot must reach the scanned-out
        // storage. A carved VRAM test pattern is not a desktop fallback: it
        // replaces the live desktop with color bars. Fail before creating any
        // display channels if the two-way BAR1 probe fails. setup_bar1_identity
        // attempts to restore the original root before returning an error.
        if let Err(status) = backend.setup_bar1_identity() {
            backend.display.connection_poll_stopped = true;
            return Err(StartError::Bar1(status));
        }
        let session = backend.open().map_err(StartError::Rm)?;
        backend.initialize_instance()?;
        let mut stage = Stage2::new(session);
        let result = stage
            .bring_up(&mut backend)
            .map(|_| ())
            .map_err(StartError::Rm);
        self.connected = stage.connection_probe().map_or(0, |probe| probe.initial);
        self.stage = Some(stage);
        result
    }

    pub fn active(&self) -> Option<&ActiveDisplay> {
        self.stage
            .as_ref()?
            .active()
            .filter(|display| display.display_id & self.connected != 0)
    }

    pub fn poll_hotplug<I: BootIo, B: DisplayDma<Buffer = M>>(
        &mut self,
        gsp: &mut Session<I, B>,
    ) -> Hotplug {
        if self.connection_poll_stopped {
            return Hotplug::Stopped;
        }
        let Some(probe) = self.stage.as_ref().and_then(Stage2::connection_probe) else {
            return Hotplug::Stopped;
        };
        let sample = probe.sample(&mut Backend {
            gsp,
            display: self,
            next_handle: RESOURCE_HANDLE_BASE,
            control_timeout_ms: CONNECT_POLL_TIMEOUT_MS,
            #[cfg(not(test))]
            core_raster_before_put: None,
        });
        let mask = match sample {
            Ok(mask) => mask,
            Err(DisplayError::Rm { status: 0x55, .. }) => {
                // R580 NV_ERR_NOT_READY.
                self.candidate = None;
                return Hotplug::Unchanged;
            }
            Err(error) => {
                // Session::rm_rpc can time out after publishing a command.
                // Repeating a transport failure would fill a stalled ring.
                self.connection_poll_stopped = true;
                return Hotplug::ProbeFailed(error);
            }
        };
        // Two successful samples confirm a physical transition. A retry or
        // an unchanged sample breaks the sequence and never tears down scanout.
        if mask == self.connected {
            self.candidate = None;
            return Hotplug::Unchanged;
        }
        if self.candidate.replace(mask) != Some(mask) {
            return Hotplug::Unchanged;
        }
        self.candidate = None;
        let had_active = self.active().is_some();
        self.connected = mask;
        if had_active && self.active().is_some() {
            return Hotplug::Unchanged;
        }
        if mask == 0 {
            return Hotplug::Disconnected;
        }
        // A disconnected Active stage still owns its resources. Even if the
        // same output is back, give it a fresh probe and training attempt.
        match self.restart(gsp) {
            Ok(()) => Hotplug::Ready,
            Err(error) => Hotplug::Failed(error),
        }
    }

    fn restart<I: BootIo, B: DisplayDma<Buffer = M>>(
        &mut self,
        gsp: &mut Session<I, B>,
    ) -> Result<(), StartError> {
        self.close(gsp).map_err(StartError::Quiesce)?;
        if !self.buffers.is_empty() {
            // TU102 dev_display_withoffset.ref.txt: wait for DEALLOC, with
            // no pending method reads, execution or notifier writes.
            let window_reg = WINDOW0_STATUS + 4 * u32::from(self.window_index);
            gsp.poll_display(DISPLAY_TIMEOUT_MS, |bar0| {
                let core = read_control(bar0, CORE_STATUS)?;
                let window = read_control(bar0, window_reg)?;
                Ok(core & (DMA_BUSY | 0x001f_0000) == 0 && window & (DMA_BUSY | 0x000f_0000) == 0)
            })
            .map_err(StartError::Quiesce)?;
        }
        self.start(gsp)
    }

    pub fn desktop_scanout_ready(&self) -> bool {
        let Some(active) = self.active() else {
            return false;
        };
        let range = active.buffers[active.front_buffer].range;
        self.bar1_phys != 0
            && range.aperture == Aperture::Vram
            && range.bytes != 0
            && range
                .base
                .checked_add(range.bytes)
                .is_some_and(|end| end <= self.bar1_mapped)
    }

    pub fn info(&self) -> Option<DisplayInfo> {
        let active = self.active()?;
        let memory = active.buffers[active.front_buffer];
        let base_addr = if memory.range.aperture == Aperture::Vram {
            if self.bar1_phys != 0
                && memory
                    .range
                    .base
                    .checked_add(memory.range.bytes)
                    .is_some_and(|end| end <= self.bar1_mapped)
            {
                self.bar1_phys + memory.range.base
            } else {
                memory.range.base
            }
        } else {
            let buffer = self.buffers.iter().find(|(key, _)| *key == memory)?;
            buffer.1.physical_address().ok()?
        };
        Some(DisplayInfo {
            base_addr,
            bytes: memory.range.bytes,
            width: active.timing.horizontal.active,
            height: active.timing.vertical.active,
            stride: active.pitch_bytes,
            refresh_millihz: active.timing.refresh_millihz()?.try_into().ok()?,
            display_id: active.display_id,
            edid_bytes: active.edid.as_bytes().len().try_into().ok()?,
        })
    }

    pub fn available_modes(&self) -> Vec<DisplayModeInfo> {
        let Some(active) = self.active() else {
            return Vec::new();
        };
        let max_bytes = if self.bar1_mapped != 0 {
            self.bar1_mapped
        } else {
            active.buffers[active.front_buffer].range.bytes
        };
        let mut out = Vec::new();
        for timing in active.available_modes(max_bytes) {
            let Some(refresh) = timing.refresh_millihz().and_then(|r| u32::try_from(r).ok()) else {
                continue;
            };
            let stride = active.pitch_bytes;
            let h = timing.horizontal;
            let v = timing.vertical;
            let flags = timing.polarity.map_or(3, |p| {
                u32::from(p.positive_hsync) | (u32::from(p.positive_vsync) << 1)
            });
            if out.try_reserve(1).is_err() {
                break;
            }
            out.push(DisplayModeInfo {
                pixel_clock_hz: timing.pixel_clock_hz,
                width: h.active,
                height: v.active,
                stride,
                refresh_millihz: refresh,
                h_blank: h.front_porch + h.sync_width + h.back_porch,
                h_sync_offset: h.front_porch,
                h_sync_width: h.sync_width,
                v_blank: v.front_porch + v.sync_width + v.back_porch,
                v_sync_offset: v.front_porch,
                v_sync_width: v.sync_width,
                flags,
            });
        }
        out
    }

    pub fn set_mode<I: BootIo, B: DisplayDma<Buffer = M>>(
        &mut self,
        gsp: &mut Session<I, B>,
        width: u32,
        height: u32,
        refresh_millihz: u32,
    ) -> Result<(), StartError> {
        let Some(mut stage) = self.stage.take() else {
            return Err(StartError::Rm(DisplayError::NotActive));
        };
        let result = {
            let mut backend = Backend {
                gsp,
                display: self,
                // Mode changes reuse established surfaces and allocate no handles.
                next_handle: RESOURCE_HANDLE_BASE,
                control_timeout_ms: RM_TIMEOUT_MS,
                #[cfg(not(test))]
                core_raster_before_put: None,
            };
            stage
                .set_mode(&mut backend, width, height, refresh_millihz)
                .map(|_| ())
                .map_err(StartError::Rm)
        };
        self.stage = Some(stage);
        match &result {
            Ok(()) => {
                if let Some(active) = self.active() {
                    let w = active.timing.horizontal.active;
                    let h = active.timing.vertical.active;
                    let hz = active.timing.refresh_millihz().unwrap_or(0);
                    let pitch = active.pitch_bytes;
                    self.record_diagnostic(format_args!(
                        "Stage 2 modeset ready {w}x{h} refresh={hz} mHz pitch={pitch}"
                    ));
                }
            }
            Err(error) => {
                self.record_diagnostic(format_args!(
                    "Stage 2 modeset {width}x{height}@{refresh_millihz} mHz failed at {error}"
                ));
            }
        }
        result
    }

    pub fn close(&mut self, gsp: &mut Session<impl BootIo, impl BootDma>) -> Result<(), NvStatus> {
        self.stage = None;
        if self.root_allocated {
            check_status(gsp.rm_free_root(DISPLAY_CLIENT, RM_TIMEOUT_MS)?)?;
            self.root_allocated = false;
        }
        // GSP still owns the instance pointer. Keep both the block and the
        // DMA mappings alive through GSP unload and PCI bus-master disable.
        Ok(())
    }

    pub fn quarantine(&self) -> bool {
        for (_, buffer) in &self.buffers {
            buffer.quarantine();
        }
        !self.buffers.is_empty()
    }
}

fn reserve_instance(info: StaticInfo) -> Result<u64, NvStatus> {
    let bytes = u64::from(INSTANCE_BYTES);
    let top = info
        .heap_limit
        .checked_add(1)
        .ok_or(NvStatus::INVALID_DATA)?;
    let base = (top.min(info.fb_length) & !(bytes - 1))
        .checked_sub(bytes)
        .ok_or(NvStatus::INSUFFICIENT_RESOURCES)?;
    if base == 0 || base < info.heap_base || base >> 40 != 0 {
        return Err(NvStatus::INSUFFICIENT_RESOURCES);
    }
    Ok(base)
}

struct Backend<'a, I: BootIo, B: DisplayDma> {
    gsp: &'a mut Session<I, B>,
    display: &'a mut DisplaySession<B::Buffer>,
    next_handle: u32,
    control_timeout_ms: u32,
    #[cfg(not(test))]
    core_raster_before_put: Option<u32>,
}

impl<I: BootIo, B: DisplayDma> Backend<'_, I, B> {
    fn handle(&mut self) -> u32 {
        let handle = self.next_handle;
        self.next_handle += 1;
        handle
    }

    fn open(&mut self) -> Result<RmSession, DisplayError> {
        // reference gsp_route.rs:ensure_client and post_alloc (0x80, 0x2080).
        if self.gsp.static_info.client == DISPLAY_CLIENT {
            return Err(DisplayError::InvalidSession);
        }
        let mut root = [0; 120];
        root[..4].copy_from_slice(&DISPLAY_CLIENT.to_le_bytes());
        root[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        root[8..18].copy_from_slice(b"NVDDisplay");
        self.alloc(DISPLAY_CLIENT, 0, DISPLAY_CLIENT, 0, &mut root)
            .map_err(|error| DisplayError::Allocation { class: 0, error })?;
        self.display.root_allocated = true;
        let mut alloc = |parent, class, params: &mut [u8]| {
            self.rm_alloc(DISPLAY_CLIENT, parent, class, params)
                .map_err(|error| DisplayError::Allocation { class, error })
        };
        let device = alloc(DISPLAY_CLIENT, 0x0080, &mut [0; 56])?;
        let subdevice = alloc(device, 0x2080, &mut [0; 4])?;
        Ok(RmSession {
            client: DISPLAY_CLIENT,
            device,
            subdevice,
            subdevice_instance: 0,
        })
    }

    fn alloc(
        &mut self,
        client: u32,
        parent: u32,
        object: u32,
        class: u32,
        params: &mut [u8],
    ) -> Result<(), BackendError> {
        self.gsp
            .rm_alloc(client, parent, object, class, params, RM_TIMEOUT_MS)
            .and_then(check_status)
            .map_err(error)
    }

    fn initialize_instance(&mut self) -> Result<(), StartError> {
        self.with_instance(|bar0| {
            // Validate the mapped VRAM before passing its address to GSP.
            let last = PRAMIN + INSTANCE_BYTES - 4;
            const PATTERN: u32 = 0x4e56_4432;
            bar0.write32(last, PATTERN)?;
            if read_control(bar0, last)? != PATTERN {
                return Err(NvStatus::INVALID_STATE);
            }
            for offset in (0..INSTANCE_BYTES).step_by(4) {
                bar0.write32(PRAMIN + offset, 0)?;
            }
            Ok(())
        })
        .and_then(|()| self.flush())
        .map_err(StartError::InstanceMemory)?;
        // gsp_route.rs:post_forwarded_free removes old display bindings after
        // RM FREE. Restart also confirmed DEALLOC before clearing them here.
        self.display.buffers.clear();
        if self.display.instance_registered {
            return Ok(());
        }
        let mut params = [0; 24];
        params[..8].copy_from_slice(&self.display.instance.to_le_bytes());
        params[8..16].copy_from_slice(&u64::from(INSTANCE_BYTES).to_le_bytes());
        params[16..20].copy_from_slice(&2u32.to_le_bytes()); // ADDR_FBMEM
        params[20..24].copy_from_slice(&1u32.to_le_bytes()); // NV_MEMORY_UNCACHED
        let info = self.gsp.static_info;
        self.gsp
            .rm_control(
                info.client,
                info.subdevice,
                WRITE_INSTANCE_MEMORY,
                &mut params,
                RM_TIMEOUT_MS,
            )
            .and_then(check_status)
            .map_err(StartError::RegisterInstanceMemory)?;
        self.display.instance_registered = true;
        Ok(())
    }

    fn with_instance(
        &mut self,
        write: impl FnOnce(&mut Tu106<I>) -> Result<(), NvStatus>,
    ) -> Result<(), NvStatus> {
        let target = (self.display.instance >> 16) as u32;
        let bar0 = self.gsp.bar0();
        let previous = read_control(bar0, BAR0_WINDOW)?;
        if previous == target {
            return write(bar0);
        }
        let result = (|| {
            bar0.write32(BAR0_WINDOW, target)?;
            if read_control(bar0, BAR0_WINDOW)? != target {
                return Err(NvStatus::INVALID_STATE);
            }
            write(bar0)
        })();
        result.and(bar0.write32(BAR0_WINDOW, previous))
    }

    fn flush(&mut self) -> Result<(), NvStatus> {
        self.gsp.dma_backend().fence();
        self.gsp.bar0().write32(FB_FLUSH, 1)?;
        self.gsp
            .poll_display(20, |bar0| Ok(read_control(bar0, FB_FLUSH)? & 3 == 0))
    }

    fn with_pramin<T>(
        &mut self,
        addr: u64,
        bytes: u64,
        access: impl FnOnce(&mut Tu106<I>, u32) -> Result<T, NvStatus>,
    ) -> Result<T, NvStatus> {
        let aligned = addr & !0xffff;
        let offset = addr - aligned;
        if offset
            .checked_add(bytes)
            .is_none_or(|end| end > PRAMIN_BYTES)
        {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let target = (aligned >> 16) as u32;
        let bar0 = self.gsp.bar0();
        let previous = read_control(bar0, BAR0_WINDOW)?;
        if previous == target {
            return access(bar0, PRAMIN + offset as u32);
        }
        let result = (|| {
            bar0.write32(BAR0_WINDOW, target)?;
            if read_control(bar0, BAR0_WINDOW)? != target {
                return Err(NvStatus::INVALID_STATE);
            }
            access(bar0, PRAMIN + offset as u32)
        })();
        let restore = bar0.write32(BAR0_WINDOW, previous);
        match (result, restore) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(err), _) => Err(err),
            (Ok(_), Err(err)) => Err(err),
        }
    }

    fn pramin_read32(&mut self, addr: u64) -> Result<u32, NvStatus> {
        if addr & 3 != 0 {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        self.with_pramin(addr, 4, |bar0, offset| bar0.read32(offset))
    }

    fn pramin_write32(&mut self, addr: u64, value: u32) -> Result<(), NvStatus> {
        if addr & 3 != 0 {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        self.with_pramin(addr, 4, |bar0, offset| bar0.write32(offset, value))
    }

    fn pramin_read64(&mut self, addr: u64) -> Result<u64, NvStatus> {
        if addr & 7 != 0 {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        self.with_pramin(addr, 8, |bar0, offset| {
            let lo = bar0.read32(offset)?;
            let hi = bar0.read32(offset + 4)?;
            Ok(u64::from(lo) | (u64::from(hi) << 32))
        })
    }

    fn pramin_write64(&mut self, addr: u64, value: u64) -> Result<(), NvStatus> {
        if addr & 7 != 0 {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        self.with_pramin(addr, 8, |bar0, offset| {
            bar0.write32(offset, value as u32)?;
            bar0.write32(offset + 4, (value >> 32) as u32)
        })
    }

    fn pramin_zero(&mut self, base: u64, bytes: u64) -> Result<(), NvStatus> {
        if base & 3 != 0 || bytes & 3 != 0 {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let bar0 = self.gsp.bar0();
        let previous = read_control(bar0, BAR0_WINDOW)?;
        let result = (|| -> Result<(), NvStatus> {
            let mut written = 0u64;
            while written < bytes {
                let addr = base + written;
                let aligned = addr & !0xffff;
                let offset = (addr - aligned) as u32;
                let target = (aligned >> 16) as u32;
                bar0.write32(BAR0_WINDOW, target)?;
                if read_control(bar0, BAR0_WINDOW)? != target {
                    return Err(NvStatus::INVALID_STATE);
                }
                let chunk = (PRAMIN_BYTES - u64::from(offset)).min(bytes - written) & !3;
                for word in (0..chunk as u32).step_by(4) {
                    bar0.write32(PRAMIN + offset + word, 0)?;
                }
                written += chunk;
            }
            Ok(())
        })();
        result.and(bar0.write32(BAR0_WINDOW, previous))
    }

    fn wait_mmu_invalidate(&mut self) -> Result<(), NvStatus> {
        self.gsp.poll_display(BAR1_TLB_TIMEOUT_MS, |bar0| {
            Ok(read_control(bar0, VF_MMU_INVALIDATE)? & (1 << 31) == 0)
        })
    }

    /// reference/nvdriver/src/nvidia/src/gpu/ga10x_gsp.rs:VfTlbInvalidate::TuringBar1
    /// and R580 kern_gmmu_tu102.c:kgmmuCommitTlbInvalidate_TU102.
    fn tlb_invalidate_turing_bar1(&mut self, root: u64) -> Result<(), NvStatus> {
        self.wait_mmu_invalidate()?;
        let bar0 = self.gsp.bar0();
        // ADDR starts at bit 4 with VRAM aperture (bit 1) clear.
        bar0.write32(VF_MMU_INVALIDATE_PDB, ((root >> 12) as u32) << 4)?;
        bar0.write32(
            VF_MMU_INVALIDATE_UPPER_PDB,
            ((root >> 40) as u32) & 0xf_ffff,
        )?;
        bar0.write32(VF_MMU_INVALIDATE, VF_MMU_INVALIDATE_TURING_BAR1)?;
        self.wait_mmu_invalidate()
    }

    fn update_bar1_root(&mut self, root: u64, entry: u64) -> Result<(), NvStatus> {
        self.pramin_write64(root, entry)?;
        self.flush()?;
        if self.pramin_read64(root)? != entry {
            return Err(NvStatus::INVALID_STATE);
        }
        self.tlb_invalidate_turing_bar1(root)
    }

    // R580 kern_bus_tu102.c:kbusBar1InstBlkBind_TU102 polls the VF alias.
    // GSP owns the instance block. Neither FB_FLUSH nor TLB invalidation
    // establishes that a pending bind has reached FB.
    fn wait_bar1_bind(&mut self) -> Result<(), NvStatus> {
        let mut first = None;
        let mut last = None;
        let result = self.gsp.poll_display(BAR1_TLB_TIMEOUT_MS, |bar0| {
            let status = bar0.read32(VF_BIND_STATUS)?;
            first.get_or_insert(status);
            last = Some(status);
            Ok(crate::hal_mmio::control_word(status)? & VF_BAR1_BIND_BUSY == 0)
        });
        self.display.buffer_diagnostic(format_args!(
            "Stage 2 BAR1 bind first={first:x?} last={last:x?} result={result:x?}"
        ));
        result
    }

    fn check_bar1_pci(&mut self) -> Result<(), NvStatus> {
        // PCI Type 0 header, BAR1 is a 64-bit memory BAR on TU106.
        let io = &mut self.gsp.bar0().io;
        let command = io.config_read16(PCI_COMMAND);
        let lo = io.config_read32(0x14);
        let hi = io.config_read32(0x18);
        let base = (u64::from(hi) << 32) | u64::from(lo & !0xf);
        let mapped = self.display.bar1_phys;
        self.display.buffer_diagnostic(format_args!(
            "Stage 2 BAR1 PCI command={command:#x} lo={lo:#x} hi={hi:#x} mapped={mapped:#x}"
        ));
        if command == u16::MAX || lo == u32::MAX || hi == u32::MAX {
            return Err(NvStatus::GPU_IS_LOST);
        }
        if command & PCI_MEMORY == 0 || lo & 7 != 4 || base == 0 || base != mapped {
            return Err(NvStatus::INVALID_STATE);
        }
        Ok(())
    }

    // R580 kern_gmmu_gv100.c:kgmmuServicePriFaults_GV100 rebinds BAR1
    // for a BAR1 engine fault. Our trigger is the measured TU106 failed
    // marker, never stale FAULT_INFO. Do not acknowledge GSP-owned faults.
    fn rebind_bar1(&mut self, block: u32, root: u64, pd1: u64, va: u64) -> Result<(), NvStatus> {
        self.check_bar1_pci()?;
        // tu102/dev_vm.h: virtual mode, VID_MEM target, 28-bit page number.
        crate::hal_mmio::control_word(block)?;
        let instance = u64::from(block & 0x0fff_ffff) << 12;
        if block & 0xf000_0000 != 0x8000_0000
            || instance == 0
            || instance + MMU_PAGE_BYTES > self.gsp.static_info.fb_length
        {
            return Err(NvStatus::INVALID_STATE);
        }
        // reference/nvdriver/src/nvidia/src/mmu/{bar1_setup,ramin}.rs:
        // base PDB at +0x200 (target VID, version 2), VA limit at +0x208.
        let pdb = self.pramin_read64(instance + 0x200)?;
        let limit = self.pramin_read64(instance + 0x208)?;
        self.display.buffer_diagnostic(format_args!(
            "Stage 2 BAR1 instance={instance:#x} pdb={pdb:#x} root={root:#x} limit={limit:#x}"
        ));
        if pdb & !0xfff != root || pdb & 0x403 != 0x400 || (limit | 0xfff) < va + 7 {
            return Err(NvStatus::INVALID_STATE);
        }

        // Compare each level at its allocated address. Never follow a
        // device-supplied pointer through an unverified directory.
        let pd2 = pd1 + MMU_PAGE_BYTES;
        let pd0 = pd1 + (2 + (va >> 29)) * MMU_PAGE_BYTES;
        let path = [
            self.pramin_read64(root)?,
            self.pramin_read64(pd2)?,
            self.pramin_read64(pd1 + (va >> 29) * 8)?,
            self.pramin_read64(pd0 + ((va >> 21) & 0xff) * 16)?,
        ];
        let expected = [
            pde_vid(pd2),
            pde_vid(pd1),
            pde_vid(pd0),
            pte_vram_2m(va & !(BAR1_LARGE_PAGE_BYTES - 1)),
        ];
        self.display.buffer_diagnostic(format_args!(
            "Stage 2 BAR1 walk va={va:#x} pd3..pd0={path:x?} expected={expected:x?}"
        ));
        if path != expected {
            return Err(NvStatus::INVALID_STATE);
        }

        // R580 kern_bus_tu102.c:kbusBar1InstBlkBind_TU102. Reissue
        // only the unchanged GSP binding, flush CPU writes and wait for
        // both pending and outstanding to drain before any BAR1 access.
        let bar0 = self.gsp.bar0();
        if read_control(bar0, VF_BIND_STATUS)? & VF_BAR1_BIND_BUSY != 0
            || read_control(bar0, VF_BAR1_BLOCK)? != block
            || read_control(bar0, VF_MMU_FAULT_STATUS)? != 0
        {
            return Err(NvStatus::INVALID_STATE);
        }
        bar0.write32(VF_BAR1_BLOCK, block)?;
        self.gsp.dma_backend().fence();
        self.wait_bar1_bind()?;
        if read_control(self.gsp.bar0(), VF_BAR1_BLOCK)? != block {
            return Err(NvStatus::INVALID_STATE);
        }
        Ok(())
    }

    /// reference/nvdriver/src/nvidia/kernel/ga10x_mem.rs:bar1_check.
    fn bar1_check(
        &mut self,
        mapped_len: u64,
        probe_va: u64,
        root: u64,
        pd1: u64,
    ) -> Result<(u32, u32), NvStatus> {
        let entry = pde_vid(pd1 + MMU_PAGE_BYTES);
        self.check_bar1_pci()?;
        self.wait_bar1_bind()?;
        self.gsp
            .bar0()
            .io
            .map_bar1_range_uncached(probe_va, MMU_PAGE_BYTES)?;
        let result = (|| {
            for attempt in 1..=BAR1_PROBE_ATTEMPTS {
                let mut reverse = false;
                let mut recover = None;
                let probe = (|| {
                    self.pramin_write32(probe_va, BAR1_CHECK_PRAMIN_TO_BAR1)?;
                    self.flush()?;
                    let marker = self.pramin_read32(probe_va)?;
                    if marker != BAR1_CHECK_PRAMIN_TO_BAR1 {
                        self.display.buffer_diagnostic(format_args!(
                            "Stage 2 BAR1 PRAMIN mismatch va={probe_va:#x} marker={marker:#x} reverse skipped"
                        ));
                        return Err(NvStatus::INVALID_STATE);
                    }
                    let got = self.gsp.bar0().io.bar1_read32(0)?;
                    if got != marker {
                        // Capture volatile fault state before more PRAMIN traffic.
                        // Leave acknowledgement and recovery to GSP-RM.
                        let bar0 = self.gsp.bar0();
                        let fault = bar0.read32(VF_MMU_FAULT_STATUS);
                        let info = bar0.read32(VF_MMU_FAULT_INFO);
                        let lo = bar0.read32(VF_MMU_FAULT_ADDR_LO);
                        let hi = bar0.read32(VF_MMU_FAULT_ADDR_HI);
                        let inst_lo = bar0.read32(VF_MMU_FAULT_INST_LO);
                        let inst_hi = bar0.read32(VF_MMU_FAULT_INST_HI);
                        let bind = bar0.read32(VF_BIND_STATUS);
                        let block = bar0.read32(VF_BAR1_BLOCK);
                        let current = self.pramin_read64(root);
                        let invalidate = self.gsp.bar0().read32(VF_MMU_INVALIDATE);
                        self.display.buffer_diagnostic(format_args!(
                            "Stage 2 BAR1 forward probe attempt={attempt} va={probe_va:#x} len={mapped_len:#x} got={got:#x} reverse skipped root_entry={current:x?} invalidate={invalidate:x?} bind={bind:x?} block={block:x?} fault={fault:x?} info={info:x?} addr={hi:x?}/{lo:x?} fault_inst={inst_hi:x?}/{inst_lo:x?} marker={marker:#x}"
                        ));
                        if got == u32::MAX {
                            return Err(NvStatus::GPU_IS_LOST);
                        }
                        if current? != entry {
                            return Err(NvStatus::INVALID_STATE);
                        }
                        crate::hal_mmio::control_word(invalidate?)?;
                        // Once only, for the captured TU106 signature. No
                        // BAR1 stores until a subsequent forward read matches.
                        if attempt == 1 && got & 0xffff_ff00 == 0xbad0_ac00 && fault? == 0 {
                            recover = Some(block?);
                        }
                        return Ok(None);
                    }
                    // Neither retries nor cleanup may write through an unverified BAR1.
                    reverse = true;
                    self.gsp
                        .bar0()
                        .io
                        .bar1_write32(4, BAR1_CHECK_BAR1_TO_PRAMIN)?;
                    self.gsp.dma_backend().fence();
                    // Drain posted stores before checking through PRAMIN.
                    let _ = self.gsp.bar0().io.bar1_read32(4)?;
                    self.flush()?;
                    let back = self.pramin_read32(probe_va + 4)?;
                    if back != BAR1_CHECK_BAR1_TO_PRAMIN {
                        self.display.buffer_diagnostic(format_args!(
                            "Stage 2 BAR1 reverse mismatch va={probe_va:#x} got={got:#x} back={back:#x}"
                        ));
                        return Err(NvStatus::INVALID_STATE);
                    }
                    Ok(Some((got, back)))
                })();
                // Also clear scratch on transport errors. Attempt each cleanup
                // operation even if the previous one failed.
                let mut cleanup = self.pramin_write32(probe_va, 0);
                if reverse {
                    cleanup = cleanup.and(self.pramin_write32(probe_va + 4, 0));
                }
                let cleanup = cleanup.and(self.flush());
                let sample = probe?;
                cleanup?;
                if let Some(pair) = sample {
                    return Ok(pair);
                }
                if let Some(block) = recover {
                    let result = self.rebind_bar1(block, root, pd1, probe_va);
                    self.display.buffer_diagnostic(format_args!(
                        "Stage 2 BAR1 rebind block={block:#x} result={result:x?}"
                    ));
                    result?;
                }
                if attempt < BAR1_PROBE_ATTEMPTS {
                    self.tlb_invalidate_turing_bar1(root)?;
                    self.wait_bar1_bind()?;
                }
            }
            Err(NvStatus::INVALID_STATE)
        })();
        self.gsp.bar0().io.unmap_bar1();
        result
    }

    /// Maps VRAM [0, min(bar1_size, align_up(fb_length, 512 MiB))) 1:1 into
    /// BAR1 under GSP-RM's Turing MMU v2 BAR1 root using 2 MiB pages.
    /// reference/nvdriver/src/nvidia/kernel/ga10x_mem.rs:bar1_identity.
    fn setup_bar1_identity(&mut self) -> Result<(), NvStatus> {
        if self.display.bar1_mapped != 0 {
            return Ok(());
        }
        let pci = self.gsp.bar0().io.info();
        self.display.bar1_phys = pci.bar1;
        let root = self.gsp.static_info.bar1_pde;
        let fb_length = self.gsp.static_info.fb_length;
        if root == 0 || root & (MMU_PAGE_BYTES - 1) != 0 || root >= fb_length {
            self.display.record_diagnostic(format_args!(
                "Stage 2 BAR1 identity skipped invalid root={root:#x} fb={fb_length:#x}"
            ));
            return Err(NvStatus::INVALID_DATA);
        }
        let Some((len, n_pd0)) = bar1_identity_extent(pci.bar1_size, fb_length) else {
            self.display.record_diagnostic(format_args!(
                "Stage 2 BAR1 identity skipped bar1_size={:#x} fb={fb_length:#x}",
                pci.bar1_size
            ));
            return Err(NvStatus::INVALID_DATA);
        };
        let old = self.pramin_read64(root)?;
        if crate::hal_mmio::control_word(old as u32).is_err()
            || crate::hal_mmio::control_word((old >> 32) as u32).is_err()
        {
            self.display.record_diagnostic(format_args!(
                "Stage 2 BAR1 identity unreadable root={root:#x} old={old:#x}"
            ));
            return Err(NvStatus::INVALID_STATE);
        }
        let prev_vram_top = self.display.vram_top;
        // Match reference/nvdriver/src/nvidia/kernel/ga10x_mem.rs::bar1_identity:
        // two contiguous upper-directory pages followed by separate PD0
        // pages. The BAR1 root points at the last upper page; that page points
        // down through the first upper page to PD0.
        let upper_pages = 2u64;
        let pt_pages = upper_pages
            .checked_add(n_pd0 as u64)
            .ok_or(NvStatus::INSUFFICIENT_RESOURCES)?;
        let pt_bytes = pt_pages
            .checked_mul(MMU_PAGE_BYTES)
            .ok_or(NvStatus::INSUFFICIENT_RESOURCES)?;
        // Choose scratch before installing the root. Keep the whole page
        // outside the live console, page tables and display instance.
        let console_end = match self.gsp.bar0().io.boot_console_info() {
            Some(info) => info
                .bar1_offset
                .checked_add(u64::from(info.row_bytes) * u64::from(info.height))
                .ok_or(NvStatus::INVALID_DATA)?,
            None => 0,
        };
        let probe_va = self
            .gsp
            .static_info
            .heap_base
            .max(console_end)
            .checked_next_multiple_of(MMU_PAGE_BYTES)
            .and_then(|base| base.checked_add(MMU_PAGE_BYTES))
            .ok_or(NvStatus::INVALID_DATA)?;
        let probe_end = probe_va
            .checked_add(MMU_PAGE_BYTES)
            .ok_or(NvStatus::INVALID_DATA)?;
        let pt_base = self.reserve_vram(pt_bytes, MMU_PAGE_BYTES)?;
        if probe_end > len.min(pt_base) || (probe_va <= root && root < probe_end) {
            self.display.vram_top = prev_vram_top;
            self.display.record_diagnostic(format_args!(
                "Stage 2 BAR1 invalid probe va={probe_va:#x} len={len:#x} pt={pt_base:#x} root={root:#x}"
            ));
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let pd1 = pt_base;
        let pd0 = pt_base + upper_pages * MMU_PAGE_BYTES;

        let build = (|| -> Result<(), NvStatus> {
            self.pramin_zero(pt_base, pt_bytes)?;
            let mut va = 0u64;
            while va < len {
                self.pramin_write64(pd0 + (va >> 21) * 16, pte_vram_2m(va))?;
                va += BAR1_LARGE_PAGE_BYTES;
            }
            for index in 0..n_pd0 as u64 {
                self.pramin_write64(pd1 + index * 8, pde_vid(pd0 + index * MMU_PAGE_BYTES))?;
            }
            for index in 1..upper_pages {
                self.pramin_write64(
                    pd1 + index * MMU_PAGE_BYTES,
                    pde_vid(pd1 + (index - 1) * MMU_PAGE_BYTES),
                )?;
            }
            self.flush()
        })();
        if let Err(status) = build {
            self.display.vram_top = prev_vram_top;
            self.display.record_diagnostic(format_args!(
                "Stage 2 BAR1 identity table build failed status={:#x}",
                status.0
            ));
            return Err(status);
        }

        let entry = pde_vid(pd1 + (upper_pages - 1) * MMU_PAGE_BYTES);
        match self
            .update_bar1_root(root, entry)
            .and_then(|()| self.bar1_check(len, probe_va, root, pd1))
        {
            Ok((got, back)) => {
                self.display.bar1_mapped = len;
                self.gsp.gpu_bar1_mapped = len;
                self.display.bar1_pt_floor = self.display.vram_top;
                self.display.record_diagnostic(format_args!(
                    "Stage 2 BAR1 identity mapped bytes={len:#x} root={root:#x} pd1={pd1:#x} pd0={pd0:#x} check={got:#x}/{back:#x}"
                ));
                Ok(())
            }
            Err(status) => {
                let rollback = self.update_bar1_root(root, old);
                if rollback.is_ok() {
                    self.display.vram_top = prev_vram_top;
                } else {
                    self.display.bar1_pt_floor = self.display.vram_top;
                }
                self.display.record_diagnostic(format_args!(
                    "Stage 2 BAR1 identity failed status={:#x} root={root:#x} rollback={rollback:x?}",
                    status.0
                ));
                Err(status)
            }
        }
    }

    fn adopt_boot_scanout_vram(&mut self, layout: ScanoutLayout, bytes: u64) -> Option<u64> {
        let mapped = self.display.bar1_mapped;
        if mapped == 0 {
            return None;
        }
        let console = self.gsp.bar0().io.boot_console_info();
        let base = if let Some(info) = console {
            let matches = info.width == layout.width
                && info.height == layout.height
                && info.row_bytes == layout.pitch_bytes
                && info.bar1_offset & 0xfff == 0
                && info
                    .bar1_offset
                    .checked_add(bytes)
                    .is_some_and(|end| end <= mapped && end <= self.display.vram_top);
            if !matches {
                self.display.record_diagnostic(format_args!(
                    "Stage 2 boot console mismatch console={info:?} layout={layout:?} mapped={mapped:#x}"
                ));
                return None;
            }
            info.bar1_offset
        } else if bytes <= crate::gsp_boot::GOP_END
            && bytes <= mapped
            && bytes <= self.display.vram_top
        {
            // EFI GOP on TU106 maps .Display_boot at BAR1 + 0x0 -> VRAM + 0x0,
            // Only the GOP reservation is known safe without console geometry.
            // heap_base now includes the CPU-visible GPU heap.
            0
        } else {
            return None;
        };
        self.display.record_diagnostic(format_args!(
            "Stage 2 live desktop scanout VRAM base={base:#x} bytes={bytes:#x} pitch={} bar1_mapped={mapped:#x} console={console:?}",
            layout.pitch_bytes
        ));
        Some(base)
    }

    fn reserve_vram(&mut self, bytes: u64, alignment: u64) -> Result<u64, NvStatus> {
        let align = alignment.max(u64::from(INSTANCE_BYTES));
        if bytes == 0 || !align.is_power_of_two() {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let span = bytes
            .checked_next_multiple_of(align)
            .ok_or(NvStatus::INSUFFICIENT_RESOURCES)?;
        let base = (self.display.vram_top & !(align - 1))
            .checked_sub(span)
            .ok_or(NvStatus::INSUFFICIENT_RESOURCES)?;
        if base == 0 || base < self.gsp.static_info.heap_base || base >> 40 != 0 {
            return Err(NvStatus::INSUFFICIENT_RESOURCES);
        }
        self.display.vram_top = base;
        Ok(base)
    }

    fn paint_bars_vram(
        &mut self,
        vram_base: u64,
        layout: ScanoutLayout,
        bytes: u64,
    ) -> Result<(), NvStatus> {
        const COLORS: [u32; 8] = [
            u32::from_le_bytes([192, 192, 192, 255]),
            u32::from_le_bytes([0, 192, 192, 255]),
            u32::from_le_bytes([192, 192, 0, 255]),
            u32::from_le_bytes([0, 192, 0, 255]),
            u32::from_le_bytes([192, 0, 192, 255]),
            u32::from_le_bytes([0, 0, 192, 255]),
            u32::from_le_bytes([192, 0, 0, 255]),
            u32::from_le_bytes([24, 24, 24, 255]),
        ];
        let ScanoutLayout {
            width,
            height,
            pitch_bytes,
        } = layout;
        if width == 0
            || height == 0
            || pitch_bytes & 3 != 0
            || vram_base & 0xffff != 0
            || u64::from(width) * 4 > u64::from(pitch_bytes)
            || u64::from(pitch_bytes) * u64::from(height) > bytes
        {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let row_bytes = width as usize * 4;
        let mut row = workspace(row_bytes)?;
        for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *pixel = COLORS[x * COLORS.len() / width as usize].to_le_bytes();
        }
        let bar0 = self.gsp.bar0();
        let previous = read_control(bar0, BAR0_WINDOW)?;
        let result = (|| -> Result<(), NvStatus> {
            let mut window_base = u64::MAX;
            let select =
                |bar0: &mut Tu106<I>, window_base: &mut u64, addr: u64| -> Result<(), NvStatus> {
                    if *window_base == u64::MAX
                        || addr < *window_base
                        || addr >= *window_base + PRAMIN_BYTES
                    {
                        let aligned = addr & !0xffff;
                        let target = (aligned >> 16) as u32;
                        bar0.write32(BAR0_WINDOW, target)?;
                        if read_control(bar0, BAR0_WINDOW)? != target {
                            return Err(NvStatus::INVALID_STATE);
                        }
                        *window_base = aligned;
                    }
                    Ok(())
                };
            for y in 0..height {
                let row_addr = vram_base + u64::from(pitch_bytes) * u64::from(y);
                let mut written = 0usize;
                while written < row_bytes {
                    let addr = row_addr + written as u64;
                    select(bar0, &mut window_base, addr)?;
                    let offset = (addr - window_base) as u32;
                    let chunk = ((PRAMIN_BYTES - (addr - window_base)) as usize)
                        .min(row_bytes - written)
                        & !3;
                    for (index, word) in row[written..written + chunk]
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .enumerate()
                    {
                        bar0.write32(
                            PRAMIN + offset + index as u32 * 4,
                            u32::from_le_bytes(*word),
                        )?;
                    }
                    written += chunk;
                }
            }
            // Verify first and last row pixels landed in VRAM.
            let expected = COLORS[0];
            select(bar0, &mut window_base, vram_base)?;
            if bar0.read32(PRAMIN + (vram_base - window_base) as u32)? != expected {
                return Err(NvStatus::INVALID_STATE);
            }
            let last_row = vram_base + u64::from(pitch_bytes) * u64::from(height - 1);
            select(bar0, &mut window_base, last_row)?;
            if bar0.read32(PRAMIN + (last_row - window_base) as u32)? != expected {
                return Err(NvStatus::INVALID_STATE);
            }
            Ok(())
        })();
        let restore = bar0.write32(BAR0_WINDOW, previous);
        result.and(restore)?;
        self.flush()?;
        self.display.record_diagnostic(format_args!(
            "Stage 2 scanout VRAM base={vram_base:#x} bytes={bytes:#x} pitch={pitch_bytes} verified"
        ));
        Ok(())
    }

    fn kick_ring(&mut self, channel: DmaChannel, words: &[u32]) -> Result<u32, SubmitError> {
        let before = |status| SubmitError::BeforePut(error(status));
        let base = channel.channel.bar0_offset();
        let bytes = u32::try_from(core::mem::size_of_val(words))
            .map_err(|_| before(NvStatus::INVALID_ARGUMENT))?;
        let mut put = 0;
        self.gsp
            .poll_display(DISPLAY_TIMEOUT_MS, |bar0| {
                let reg = read_control(bar0, base)?;
                put = reg & RING_POINTER;
                Ok(reg & PUT_LOCKED == 0 && read_control(bar0, base + GET)? & RING_POINTER == put)
            })
            .map_err(before)?;

        let (offset, jump) = ring_offset(put, bytes).map_err(before)?;
        let (_, ring) = self
            .display
            .buffers
            .iter()
            .find(|(key, _)| *key == channel.ring)
            .ok_or_else(|| before(NvStatus::INVALID_STATE))?;
        if jump {
            ring.write(u64::from(put), &RING_JUMP_TO_START.to_le_bytes())
                .map_err(before)?;
        }
        for (index, word) in words.iter().enumerate() {
            ring.write(u64::from(offset) + (index as u64) * 4, &word.to_le_bytes())
                .map_err(before)?;
        }
        let end = offset + bytes;
        if matches!(channel.channel, Channel::Window(_)) {
            self.log_window_state(channel.channel, "before PUT");
        }
        #[cfg(not(test))]
        if channel.channel == Channel::Core {
            let raster = RG_DPCA + RG_HEAD_STRIDE * u32::from(channel.head);
            self.core_raster_before_put = read_control(self.gsp.bar0(), raster).ok();
        }
        self.gsp.dma_backend().fence();
        self.gsp
            .bar0()
            .write32(base, end)
            .map_err(|status| SubmitError::CompletionUnknown(error(status)))?;
        Ok(end)
    }

    fn wait_ring(&mut self, channel: DmaChannel, end: u32) -> Result<(), SubmitError> {
        let after = |status| SubmitError::CompletionUnknown(error(status));
        let base = channel.channel.bar0_offset();
        let (status_reg, mask, idle) = match channel.channel {
            Channel::Core => (CORE_STATUS, DMA_BUSY | 0x001f_00ff, CORE_IDLE),
            Channel::Window(index) => (
                WINDOW0_STATUS + 4 * u32::from(index),
                DMA_BUSY | 0x000f_0fff,
                WINDOW_IDLE,
            ),
        };
        #[cfg(not(test))]
        let mut control_events_seen = None;
        let completion = self.gsp.poll_display(DISPLAY_TIMEOUT_MS, |bar0| {
            let status = read_control(bar0, status_reg)?;
            #[cfg(not(test))]
            if channel.channel == Channel::Core
                && let Ok(events) = read_control(bar0, CTRL_DISP_EVENTS)
            {
                // Retain events observed before GSP clears them.
                control_events_seen = Some(control_events_seen.unwrap_or(0) | events);
            }
            if status & 0xf == STG1_EXCEPTION
                || (matches!(channel.channel, Channel::Window(_))
                    && status & 0xf00 == WIN_UPDATE_EXCEPTION)
            {
                return Err(NvStatus::INVALID_STATE);
            }
            Ok(status & mask == idle && read_control(bar0, base + GET)? & RING_POINTER == end)
        });
        let completion = completion.and_then(|()| {
            if matches!(channel.channel, Channel::Window(_)) {
                let timing_status = VBLANK_STATUS_W1C + 4 * u32::from(channel.head);
                // Clear stale LAST_DATA after UPDATE retires. A fresh scan
                // boundary confirms release of the previous scanout buffer.
                self.gsp.bar0().write32(timing_status, VBLANK_LAST_DATA)?;
                self.gsp.poll_display(DISPLAY_TIMEOUT_MS, |bar0| {
                    Ok(read_control(bar0, timing_status)? & VBLANK_LAST_DATA != 0)
                })?;
                self.gsp.bar0().write32(timing_status, VBLANK_LAST_DATA)?;
            }
            Ok(())
        });
        if let Err(status) = completion {
            #[cfg(not(test))]
            self.log_channel_failure(channel, status_reg, end, control_events_seen);
            if matches!(channel.channel, Channel::Window(_)) {
                self.log_window_state(channel.channel, "after failure");
            }
            return Err(after(status));
        }
        Ok(())
    }

    fn log_window_state(&mut self, channel: Channel, phase: &str) {
        // NVIDIA TU102 dev_display_withoffset.ref.txt: channel ASSEMBLY and
        // ARMED banks, PBCLIENT_WIN, and FE_INST_MEM0/1. C57E defines each
        // method below. Read both banks because an UPDATE validates ASSEMBLY.
        let base = channel.bar0_offset();
        let bar0 = self.gsp.bar0();
        let target = bar0.read32(0x610010);
        let instance = bar0.read32(0x610014);
        let client = bar0.read32(0x610b2c + 16 * u32::from(channel.number()));
        let chn_status = match channel {
            Channel::Core => bar0.read32(CORE_STATUS),
            Channel::Window(index) => bar0.read32(WINDOW0_STATUS + 4 * u32::from(index)),
        };
        let reserved = self.display.instance;
        self.display.record_diagnostic(format_args!(
            "Stage 2 {channel:?} {phase} instance_target={target:x?} instance_address={instance:x?} reserved={reserved:#x} pbclient={client:x?} client={DISPLAY_CLIENT:#x} chn_status={chn_status:x?}",
        ));
        for (method, name) in [
            (0x218, "semaphore"),
            (0x21c, "notifier"),
            (0x224, "size"),
            (0x228, "storage"),
            (0x22c, "params"),
            (0x230, "pitch"),
            (0x240, "iso0"),
            (0x244, "iso1"),
            (0x248, "iso2"),
            (0x24c, "iso3"),
            (0x250, "iso4"),
            (0x254, "iso5"),
            (0x260, "offset0"),
            (0x290, "point_in"),
            (0x298, "size_in"),
            (0x2a4, "size_out"),
            (0x2a8, "input_scaler"),
            (0x2ec, "composition"),
            (0x308, "present"),
            (0x370, "interlock"),
            (0x374, "window_interlock"),
            (0x400, "fmt_c00"),
            (0x404, "fmt_c01"),
            (0x408, "fmt_c02"),
            (0x40c, "fmt_c03"),
            (0x410, "fmt_c10"),
            (0x414, "fmt_c11"),
            (0x418, "fmt_c12"),
            (0x41c, "fmt_c13"),
            (0x420, "fmt_c20"),
            (0x424, "fmt_c21"),
            (0x428, "fmt_c22"),
            (0x42c, "fmt_c23"),
            (0x440, "ilut_control"),
            (0x444, "ilut_context"),
            (0x45c, "csc00_control"),
            (0x4bc, "csc01_control"),
            (0x500, "tmo_control"),
            (0x528, "tmo_context"),
            (0x53c, "csc10_control"),
            (0x59c, "csc11_control"),
        ] {
            let assembly = bar0.read32(base + method);
            let armed = bar0.read32(base + WINDOW_ARMED_OFFSET + method);
            self.display.record_diagnostic(format_args!(
                "Stage 2 {channel:?} {phase} {name} method={method:#x} assembly={assembly:x?} armed={armed:x?}"
            ));
        }
    }

    #[cfg(not(test))]
    fn log_channel_failure(
        &mut self,
        dma: DmaChannel,
        status_reg: u32,
        submitted_put: u32,
        control_events_seen: Option<u32>,
    ) {
        // TU102 dev_display_withoffset.ref.txt: FE_EXCEPT, FE_EXCEPTARG,
        // FE_EXCEPTERR, and EXCEPT_CHN_NUM_CORE/WIN. Read without restarting.
        let channel = dma.channel;
        let base = channel.bar0_offset();
        let exception = 0x611020 + 12 * u32::from(channel.number());
        let bar0 = self.gsp.bar0();
        let status = bar0.read32(status_reg);
        let get = bar0.read32(base + GET);
        let fault = bar0.read32(exception);
        let arg = bar0.read32(exception + 4);
        let code = bar0.read32(exception + 8);
        self.display.record_diagnostic(format_args!(
            "Stage 2 {channel:?} PUT={submitted_put:#x} GET={get:x?} CHN_STATUS={status:x?} EXCEPT={fault:x?} ARG={arg:x?} ERR={code:x?}"
        ));
        if channel == Channel::Core {
            let index = self.display.window_index;
            let window = Channel::Window(index);
            let window_put = bar0.read32(window.bar0_offset());
            let window_get = bar0.read32(window.bar0_offset() + GET);
            let window_status = bar0.read32(WINDOW0_STATUS + 4 * u32::from(index));
            let window_exception = 0x611020 + 12 * u32::from(window.number());
            let window_fault = bar0.read32(window_exception);
            let window_arg = bar0.read32(window_exception + 4);
            let window_code = bar0.read32(window_exception + 8);
            self.display.record_diagnostic(format_args!(
                "Stage 2 Window{index} PUT={window_put:x?} GET={window_get:x?} CHN_STATUS={window_status:x?} EXCEPT={window_fault:x?} ARG={window_arg:x?} ERR={window_code:x?}"
            ));
            // TU102 dev_display_withoffset.ref.txt: FE_SUPERVISOR_MAIN and
            // FE_EVT_STAT_CTRL_DISP. GSP retains ownership of these events.
            let supervisor = bar0.read32(0x6107a8);
            let pending = bar0.read32(CTRL_DISP_EVENTS);
            let head = dma.head;
            let head_state = bar0.read32(0x6107ac + 4 * u32::from(head));
            let elv = bar0.read32(0x612068 + RG_HEAD_STRIDE * u32::from(head));
            self.display.record_diagnostic(format_args!(
                "Stage 2 Core SUPERVISOR_MAIN={supervisor:x?} CTRL_DISP_EVENTS={pending:x?} head={head} SUPERVISOR_HEAD={head_state:x?} ELV_BLOCK={elv:x?}"
            ));
            // Same manual: FE_RM_INTR_{STAT,MSK,EN}_CTRL_DISP and RG_STATUS.
            let intr = read_control(bar0, 0x611c30);
            let mask = read_control(bar0, 0x611cf0);
            let enable = read_control(bar0, 0x611db0);
            self.display.record_diagnostic(format_args!(
                "Stage 2 Core CTRL_DISP_EVENTS_SEEN={control_events_seen:x?} RM_INTR_STAT={intr:x?} RM_INTR_MSK={mask:x?} RM_INTR_EN={enable:x?}"
            ));
            let stride = RG_HEAD_STRIDE * u32::from(head);
            let raster_status = read_control(bar0, RG_STATUS + stride);
            let raster = read_control(bar0, RG_DPCA + stride);
            let before = self.core_raster_before_put;
            self.display.record_diagnostic(format_args!(
                "Stage 2 head {head} RG_STATUS={raster_status:x?} RG_DPCA_BEFORE_PUT={before:x?} RG_DPCA={raster:x?}"
            ));
        }
    }
}

impl<I: BootIo, B: DisplayDma> InstMemIo for Backend<'_, I, B> {
    type Error = BackendError;

    fn write_instmem(&mut self, offset: u32, words: &[u32]) -> Result<(), BackendError> {
        let bytes = u32::try_from(core::mem::size_of_val(words))
            .map_err(|_| error(NvStatus::INVALID_ARGUMENT))?;
        if offset & 3 != 0
            || offset
                .checked_add(bytes)
                .is_none_or(|end| end > INSTANCE_BYTES)
        {
            return Err(error(NvStatus::INVALID_ARGUMENT));
        }
        self.with_instance(|bar0| {
            for (index, &word) in words.iter().enumerate() {
                bar0.write32(PRAMIN + offset + index as u32 * 4, word)?;
            }
            // A successful MMIO write does not prove the instance contents.
            // Read ordinary VRAM data without register-value sentinel checks.
            for (index, &expected) in words.iter().enumerate() {
                let address = PRAMIN + offset + index as u32 * 4;
                let actual = bar0.read32(address)?;
                if actual != expected {
                    #[cfg(not(test))]
                    crate::ffi::log(format_args!(
                        "Stage 2 instmem mismatch offset={:#x} expected={expected:#x} actual={actual:#x}",
                        offset + index as u32 * 4,
                    ));
                    return Err(NvStatus::INVALID_STATE);
                }
            }
            Ok(())
        })
        .map_err(error)?;
        let instance = self.display.instance;
        self.display.record_diagnostic(format_args!(
            "Stage 2 instmem verified base={instance:#x} offset={offset:#x} words={words:x?}"
        ));
        Ok(())
    }

    fn flush_instmem(&mut self) -> Result<(), BackendError> {
        self.flush().map_err(error)
    }
}

impl<I: BootIo, B: DisplayDma> DisplayBackend for Backend<'_, I, B> {
    fn rm_alloc(
        &mut self,
        client: u32,
        parent: u32,
        class: u32,
        params: &mut [u8],
    ) -> Result<u32, BackendError> {
        if class == nv_display::pushbuf::NVC57E {
            self.display.window_index = params[0];
        }
        let object = self.handle();
        self.alloc(client, parent, object, class, params)?;
        Ok(object)
    }

    fn rm_control(
        &mut self,
        client: u32,
        object: u32,
        command: u32,
        params: &mut [u8],
    ) -> Result<u32, BackendError> {
        #[cfg(not(test))]
        let req_data = if command == 0x0073_1343 && params.len() >= 16 {
            u32::from_le_bytes([params[12], params[13], params[14], params[15]])
        } else {
            0
        };
        let status = self
            .gsp
            .rm_control(client, object, command, params, self.control_timeout_ms)
            .map_err(error)?;
        #[cfg(not(test))]
        if self.control_timeout_ms == RM_TIMEOUT_MS
            && matches!(
                command,
                0x0073_0108
                    | 0x0073_0250
                    | 0x0073_010c
                    | 0x0073_02ad
                    | 0x0073_1152
                    | 0x0073_028b
                    | 0x0073_0295
                    | 0x0073_1369
                    | 0x0073_1360
                    | 0x0073_1341
                    | 0x0073_1343
                    | 0x5070_0457
            )
            && params.len() >= 16
        {
            let w1 = u32::from_le_bytes([params[4], params[5], params[6], params[7]]);
            let w2 = u32::from_le_bytes([params[8], params[9], params[10], params[11]]);
            let w3 = u32::from_le_bytes([params[12], params[13], params[14], params[15]]);
            let w4 = if params.len() >= 20 {
                u32::from_le_bytes([params[16], params[17], params[18], params[19]])
            } else {
                0
            };
            self.display.record_diagnostic(format_args!(
                "Stage 2 RM {command:#x}: w1={w1:#x} w2={w2:#x} w3={w3:#x} w4={w4:#x} req={req_data:#x} st={status:#x}"
            ));
        }
        Ok(status)
    }

    fn internal_control(&mut self, command: u32, params: &mut [u8]) -> Result<u32, BackendError> {
        let info = self.gsp.static_info;
        self.rm_control(info.client, info.subdevice, command, params)
    }

    fn active_raster(&mut self, head: u8) -> Option<ActiveRaster> {
        let stride = RG_HEAD_STRIDE * u32::from(head);
        let active = regs::NV_PDISP_RG_RASTER_ACTIVE_BASE + stride;
        let status = RG_STATUS + stride;
        let frame = |bar0: &mut Tu106<I>| {
            // TU102 dev_display_withoffset.ref.txt: RG_STATUS.ACT_HEAD_OPMODE
            // must be AWAKE and RG_STATUS.STALLED must be clear.
            if read_control(bar0, status)? & 0xc008 != 0x8000 {
                return Err(NvStatus::INVALID_STATE);
            }
            Ok((read_control(bar0, RG_DPCA + stride)? >> 16) as u16)
        };
        let bar0 = self.gsp.bar0();
        let raster = read_control(bar0, active);
        let register_size = raster
            .ok()
            .map(unpack_raster_active)
            .filter(|&(width, height)| {
                (1..=0x7fff).contains(&width) && (1..=0x7fff).contains(&height)
            });
        let size = register_size.or_else(|| {
            bar0.preserve_gop
                .then(|| bar0.io.boot_console_size())
                .flatten()
        });
        self.display.record_diagnostic(format_args!(
            "Stage 2 head {head} RG_RASTER_ACTIVE={raster:x?} geometry={size:?} from_console={}",
            register_size.is_none() && size.is_some()
        ));
        let (width, height) = size?;
        let original = frame(self.gsp.bar0()).ok()?;
        let mut start = None;
        let mut refresh_millihz = 0;
        // Start at a frame boundary and average at least four periods.
        self.gsp
            .poll_display(DISPLAY_TIMEOUT_MS, |bar0| {
                let current = frame(bar0)?;
                let now = bar0.now_ns();
                if let Some((first, began)) = start {
                    let frames = u64::from(current.wrapping_sub(first));
                    if frames >= 4 && now > began {
                        refresh_millihz = u32::try_from(frames * 1_000_000_000_000 / (now - began))
                            .map_err(|_| NvStatus::INVALID_DATA)?;
                        return Ok(true);
                    }
                } else if current != original {
                    start = Some((current, now));
                }
                Ok(false)
            })
            .ok()?;
        if register_size.is_some() && read_control(self.gsp.bar0(), active) != raster {
            return None;
        }
        self.display.record_diagnostic(format_args!(
            "Stage 2 head {head} active raster {width}x{height} at {refresh_millihz} mHz"
        ));
        Some(ActiveRaster {
            width,
            height,
            refresh_millihz,
        })
    }

    fn boot_window_layout(
        &mut self,
        route: CoreRoute,
        layout: ScanoutLayout,
    ) -> Result<Option<BootWindowLayout>, BackendError> {
        let bar0 = self.gsp.bar0();
        // R580 clc57d.h and clc57e.h: the armed cache uses the method offsets.
        // Verify the SOR as well as the owner. Zero alone could look like head 0.
        let sor = read_control(bar0, CORE_ARMED + 0x300 + 0x20 * u32::from(route.sor));
        let owner = read_control(bar0, CORE_ARMED + 0x1000 + 0x80 * u32::from(route.window));
        let fmt_bounds = read_control(bar0, CORE_ARMED + 0x1004 + 0x80 * u32::from(route.window));
        let usage_bounds = read_control(bar0, CORE_ARMED + 0x1010 + 0x80 * u32::from(route.window));
        let window = Channel::Window(route.window).bar0_offset() + WINDOW_ARMED_OFFSET;
        let size = read_control(bar0, window + 0x224);
        let storage = read_control(bar0, window + 0x228);
        let format = read_control(bar0, window + 0x22c);
        let planar = read_control(bar0, window + 0x230);
        let expected_sor = (route.protocol as u32) << 8 | (1 << route.head);
        let expected_size = layout.height << 16 | layout.width;
        let routed = sor.is_ok_and(|value| value & 0xfff == expected_sor)
            && owner.is_ok_and(|value| value & 0xf == u32::from(route.head));
        // C57E SET_STORAGE.MEMORY_LAYOUT selects pitch-linear storage at bit
        // 4. SET_PLANAR_STORAGE(0).PITCH is in 64-byte units.
        let pitch = planar.map(|value| (value & 0x1fff) << 6);
        let compatible = size == Ok(expected_size)
            && storage.is_ok_and(|value| value & 0x10 != 0)
            && pitch.is_ok_and(|value| value >= layout.pitch_bytes)
            && format.is_ok_and(|value| {
                let format = value & 0xff;
                format == PixelFormat::A8R8G8B8 as u32 || format == PixelFormat::X8R8G8B8 as u32
            });
        self.display.record_diagnostic(format_args!(
            "Stage 2 armed Window{} owner={owner:x?} sor={sor:x?} fmt_bounds={fmt_bounds:x?} usage_bounds={usage_bounds:x?} size={size:x?} storage={storage:x?} format={format:x?} planar={planar:x?} pitch={pitch:?} reuse={}",
            route.window,
            routed && compatible,
        ));
        if !routed {
            return Ok(None);
        }
        if !compatible {
            return Err(error(NvStatus::INVALID_STATE));
        }
        let format = match format.map_err(error)? & 0xff {
            0xcf => PixelFormat::A8R8G8B8,
            0xe6 => PixelFormat::X8R8G8B8,
            _ => return Err(error(NvStatus::INVALID_STATE)),
        };
        Ok(Some(BootWindowLayout {
            pitch_bytes: pitch.map_err(error)?,
            format,
        }))
    }

    fn confirm_boot_window(
        &mut self,
        channel: Channel,
        context_dma: u32,
    ) -> Result<(), SubmitError> {
        // R580 clc57e.h: SET_CONTEXT_DMA_ISO(0) names the scanout surface.
        let context = channel.bar0_offset() + WINDOW_ARMED_OFFSET + 0x240;
        let armed = read_control(self.gsp.bar0(), context);
        if armed == Ok(context_dma) {
            return Ok(());
        }
        let exception = 0x611020 + 12 * u32::from(channel.number());
        let bar0 = self.gsp.bar0();
        let fault = bar0.read32(exception);
        let arg = bar0.read32(exception + 4);
        let code = bar0.read32(exception + 8);
        self.display.record_diagnostic(format_args!(
            "Stage 2 {channel:?} armed scanout context={armed:x?} expected={context_dma:#x} EXCEPT={fault:x?} ARG={arg:x?} ERR={code:x?}"
        ));
        self.log_window_state(channel, "after confirm failure");
        Err(SubmitError::CompletionUnknown(error(
            armed.err().unwrap_or(NvStatus::INVALID_STATE),
        )))
    }

    fn allocate_memory(
        &mut self,
        _: RmSession,
        usage: MemoryUse,
        bytes: u64,
        alignment: u64,
    ) -> Result<DisplayMemory, BackendError> {
        match usage {
            MemoryUse::BootScanout(layout) => {
                if let Some(base) = self.adopt_boot_scanout_vram(layout, bytes) {
                    return Ok(DisplayMemory {
                        range: DmaRange {
                            base,
                            bytes,
                            aperture: Aperture::Vram,
                            contiguous: true,
                        },
                        context_dma: self.handle(),
                    });
                }
                let base = self.reserve_vram(bytes, alignment).map_err(error)?;
                self.paint_bars_vram(base, layout, bytes).map_err(error)?;
                return Ok(DisplayMemory {
                    range: DmaRange {
                        base,
                        bytes,
                        aperture: Aperture::Vram,
                        contiguous: true,
                    },
                    context_dma: self.handle(),
                });
            }
            MemoryUse::Scanout(layout) => {
                // R580 nvkms-surface.c:402-450 and nvidia_rs_modeset.c:1775-1920:
                // discrete GPUs cannot scan out ISO surfaces from system memory.
                // Carve contiguous VRAM below the display instance block and paint
                // via PRAMIN + FB_FLUSH.
                let base = self.reserve_vram(bytes, alignment).map_err(error)?;
                self.paint_bars_vram(base, layout, bytes).map_err(error)?;
                return Ok(DisplayMemory {
                    range: DmaRange {
                        base,
                        bytes,
                        aperture: Aperture::Vram,
                        contiguous: true,
                    },
                    context_dma: self.handle(),
                });
            }
            MemoryUse::Pushbuffer => {}
        }
        self.display
            .buffers
            .try_reserve(1)
            .map_err(|_| error(NvStatus::INSUFFICIENT_RESOURCES))?;
        let buffer = self
            .gsp
            .dma_backend()
            .allocate_display(bytes, alignment)
            .map_err(error)?;
        // reference gsp_route.rs:modeset_gsp_alloc_ctxdma and disp_instmem_bind.
        // R580's ContextDMA is host-side. The channel uses the physical ring
        // staged via 0x20800a58 and looks up descriptors by this handle.
        let memory = DisplayMemory {
            range: DmaRange {
                base: buffer.address(),
                bytes,
                aperture: Aperture::CoherentSystem,
                contiguous: true,
            },
            context_dma: self.handle(),
        };
        self.display.buffers.push((memory, buffer));
        Ok(memory)
    }

    fn kickoff(&mut self, channel: DmaChannel, words: &[u32]) -> Result<u32, SubmitError> {
        self.kick_ring(channel, words)
    }

    fn wait_update(&mut self, channel: DmaChannel, put: u32) -> Result<(), SubmitError> {
        self.wait_ring(channel, put)
    }

    fn delay_ms(&mut self, milliseconds: u32) {
        self.gsp.bar0().sleep_ms(milliseconds);
    }
}

// reference/nvdriver/src/nvidia/kernel/ga10x_mem.rs: MMU v2 directory and 2 MiB VRAM PTE.
const fn pde_vid(pa: u64) -> u64 {
    (pa >> 4) | 0x2
}

const fn pte_vram_2m(pa: u64) -> u64 {
    (pa >> 4) | 1
}

fn check_status(status: u32) -> Result<(), NvStatus> {
    if status == 0 {
        Ok(())
    } else {
        Err(NvStatus(status))
    }
}

fn error(status: NvStatus) -> BackendError {
    BackendError(status.0)
}

fn ring_offset(put: u32, bytes: u32) -> Result<(u32, bool), NvStatus> {
    // nvidia_rs_modeset.c:nvdisp_pb_make_room. The previous packet is fully
    // drained, so only a JUMP at the tail and a non-overlapping prefix matter.
    if put > RING_PUT_LIMIT || bytes == 0 || bytes % 4 != 0 || bytes > RING_PUT_LIMIT / 2 {
        return Err(NvStatus::INVALID_ARGUMENT);
    }
    if put + bytes + 4 > RING_PUT_LIMIT {
        Ok((0, true))
    } else {
        Ok((put, false))
    }
}
