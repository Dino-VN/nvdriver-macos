//! C ABI and ownership of XNU objects. The boot engine only sees safe adapters.

use alloc::boxed::Box;
use core::ffi::c_void;
use core::fmt::{self, Write};
use core::mem::MaybeUninit;
use core::ptr::{self, NonNull};
use core::slice;
use core::sync::atomic::{AtomicBool, Ordering};
use nv_core::gpu::gsp_boot::PageRun;
use nv_core::hardware;
use nv_core_abi::NvStatus;
use nvd_uapi::{IOKIT_MAX_INLINE_STRUCT, NVD_NOTIFY_TYPE_EVENT, NvdMemoryCookie, NvdSelector};

use crate::allocator::try_box;
use crate::display::{DisplayInfo, DisplayModeInfo, DisplaySession};
use crate::fw::MAX_FIRMWARE_BYTES;
use crate::gpu_rm::accel_maps::{AccelMaps, Pin};
use crate::gsp_boot::{self, Failure, Session};
use crate::hal_dma::XnuDma;
use crate::hal_pci::{self, BootConsole, PciInfo};
use crate::rm_dispatch::{
    self, CallError, CallLayout, Client, ClientMemory, FirmwareControl, Inventory,
};

#[repr(C)]
struct DmaInfo {
    handle: *mut c_void,
    cpu: *mut u8,
    iova: u64,
}

// SAFETY: The symbols and calling convention match nvd_xnu_hal.h and nvd_rust.h.
// The C++ kernel adapters own the underlying IOKit objects.
#[allow(dead_code)]
unsafe extern "C" {
    fn nvd_xnu_config_read8(pci: *mut c_void, offset: u32) -> u8;
    fn nvd_xnu_config_read16(pci: *mut c_void, offset: u32) -> u16;
    fn nvd_xnu_config_read32(pci: *mut c_void, offset: u32) -> u32;
    fn nvd_xnu_config_write8(pci: *mut c_void, offset: u32, value: u8);
    fn nvd_xnu_config_write16(pci: *mut c_void, offset: u32, value: u16);
    fn nvd_xnu_config_write32(pci: *mut c_void, offset: u32, value: u32);
    fn nvd_xnu_memory_enable(pci: *mut c_void, enable: bool) -> bool;
    fn nvd_xnu_bus_master(pci: *mut c_void, enable: bool) -> bool;
    fn nvd_xnu_pci_info(pci: *mut c_void, info: *mut PciInfo);
    fn nvd_xnu_boot_console_size(pci: *mut c_void, width: *mut u32, height: *mut u32) -> bool;
    fn nvd_xnu_boot_console_info(pci: *mut c_void, info: *mut BootConsole) -> bool;
    fn nvd_xnu_bar_map(pci: *mut c_void, bar: u8) -> *mut c_void;
    fn nvd_xnu_bar_map_range(pci: *mut c_void, bar: u8, offset: u64, length: u64) -> *mut c_void;
    fn nvd_xnu_bar_map_range_uncached(
        pci: *mut c_void,
        bar: u8,
        offset: u64,
        length: u64,
    ) -> *mut c_void;
    fn nvd_xnu_bar_unmap(bar: *mut c_void);
    fn nvd_xnu_mmio_read32(bar: *mut c_void, offset: u64, value: *mut u32) -> bool;
    fn nvd_xnu_mmio_write32(bar: *mut c_void, offset: u64, value: u32) -> bool;
    fn nvd_xnu_mmio_read64(bar: *mut c_void, offset: u64, value: *mut u64) -> bool;
    fn nvd_xnu_mmio_write64(bar: *mut c_void, offset: u64, value: u64) -> bool;
    fn nvd_xnu_dma_alloc(
        pci: *mut c_void,
        bytes: usize,
        alignment: usize,
        scatter: bool,
        info: *mut DmaInfo,
    ) -> bool;
    fn nvd_xnu_dma_segment(
        handle: *mut c_void,
        offset: u64,
        iova: *mut u64,
        bytes: *mut u64,
    ) -> bool;
    fn nvd_xnu_dma_physical(handle: *mut c_void, base: *mut u64) -> bool;
    fn nvd_xnu_dma_read32(handle: *mut c_void, offset: u64, value: *mut u32) -> bool;
    fn nvd_xnu_dma_write32(handle: *mut c_void, offset: u64, value: u32) -> bool;
    fn nvd_xnu_dma_free(handle: *mut c_void);
    fn nvd_xnu_dma_quarantine(handle: *mut c_void);
    fn nvd_xnu_io_fence();
    fn nvd_xnu_now_ns() -> u64;
    fn nvd_xnu_process_id() -> u32;
    fn nvd_xnu_delay_us(us: u32);
    fn nvd_xnu_sleep_ms(ms: u32);
    fn nvd_xnu_mutex_alloc() -> *mut c_void;
    fn nvd_xnu_mutex_free(lock: *mut c_void);
    fn nvd_xnu_mutex_lock(lock: *mut c_void);
    fn nvd_xnu_mutex_unlock(lock: *mut c_void);
    fn nvd_xnu_spin_alloc() -> *mut c_void;
    fn nvd_xnu_spin_free(lock: *mut c_void);
    fn nvd_xnu_spin_lock_irqsave(lock: *mut c_void) -> bool;
    fn nvd_xnu_spin_unlock_irqrestore(lock: *mut c_void, state: bool);
    fn nvd_xnu_msi_index(pci: *mut c_void) -> i32;
    fn nvd_xnu_log(ptr: *const u8, len: usize);
    fn nvd_xnu_uc_allocate_system(owner: *mut c_void, bytes: u64) -> *mut c_void;
    fn nvd_xnu_uc_retain_buffer(buffer: *mut c_void);
    fn nvd_xnu_uc_release_buffer(buffer: *mut c_void);
    fn nvd_xnu_uc_create_mapping(
        owner: *mut c_void,
        buffer: *mut c_void,
        offset: u64,
        bytes: u64,
    ) -> *mut c_void;
    fn nvd_xnu_uc_release_mapping(owner: *mut c_void, map: *mut c_void);
    fn nvd_xnu_uc_map_physical(owner: *mut c_void, physical: u64, bytes: u64) -> *mut c_void;
}

#[derive(Clone, Copy)]
pub(crate) struct Device(NonNull<c_void>);

pub(crate) struct XnuIo {
    pub device: Device,
    pub bar0: Option<Bar>,
    pub bar1: Option<Bar>,
}

fn check(success: bool, error: NvStatus) -> Result<(), NvStatus> {
    if success { Ok(()) } else { Err(error) }
}

impl Device {
    pub fn config_read16(self, offset: u32) -> u16 {
        // SAFETY: The owning IOService keeps the provider live through each call.
        unsafe { nvd_xnu_config_read16(self.0.as_ptr(), offset) }
    }

    pub fn config_read32(self, offset: u32) -> u32 {
        // SAFETY: The owning IOService keeps the provider live through each call.
        unsafe { nvd_xnu_config_read32(self.0.as_ptr(), offset) }
    }

    pub fn config_write32(self, offset: u32, value: u32) {
        // SAFETY: The worker owns PCI config access on the live provider.
        unsafe { nvd_xnu_config_write32(self.0.as_ptr(), offset, value) }
    }

    pub fn memory_enable(self, enable: bool) -> Result<(), NvStatus> {
        // SAFETY: The worker serializes changes to PCI command bits.
        let enabled = unsafe { nvd_xnu_memory_enable(self.0.as_ptr(), enable) };
        check(enabled, NvStatus::INVALID_STATE)
    }

    pub fn bus_master(self, enable: bool) -> Result<(), NvStatus> {
        // SAFETY: The worker serializes changes to PCI command bits.
        let enabled = unsafe { nvd_xnu_bus_master(self.0.as_ptr(), enable) };
        check(enabled, NvStatus::INVALID_STATE)
    }

    pub fn pci_info(self) -> PciInfo {
        let mut info = PciInfo::default();
        // SAFETY: The provider is live and info is a writable C-layout output.
        unsafe { nvd_xnu_pci_info(self.0.as_ptr(), &mut info) };
        info
    }

    pub fn boot_console_size(self) -> Option<(u32, u32)> {
        let (mut width, mut height) = (0, 0);
        // SAFETY: The provider is live and both outputs are writable for the call.
        let found = unsafe { nvd_xnu_boot_console_size(self.0.as_ptr(), &mut width, &mut height) };
        found.then_some((width, height))
    }

    pub fn boot_console_info(self) -> Option<BootConsole> {
        let mut info = BootConsole::default();
        // SAFETY: The provider is live and info is a writable C-layout output.
        let found = unsafe { nvd_xnu_boot_console_info(self.0.as_ptr(), &mut info) };
        found.then_some(info)
    }

    pub fn map_bar(self, bar: u8) -> Result<Bar, NvStatus> {
        // SAFETY: The provider is live. On success the caller owns an IOMemoryMap.
        let map = unsafe { nvd_xnu_bar_map(self.0.as_ptr(), bar) };
        NonNull::new(map)
            .map(Bar)
            .ok_or(NvStatus::INSUFFICIENT_RESOURCES)
    }

    pub fn map_bar_range(self, bar: u8, offset: u64, bytes: u64) -> Result<Bar, NvStatus> {
        // SAFETY: The provider is live and the range is validated by the C adapter.
        let map = unsafe { nvd_xnu_bar_map_range(self.0.as_ptr(), bar, offset, bytes) };
        NonNull::new(map)
            .map(Bar)
            .ok_or(NvStatus::INSUFFICIENT_RESOURCES)
    }

    pub fn map_bar_range_uncached(self, bar: u8, offset: u64, bytes: u64) -> Result<Bar, NvStatus> {
        // SAFETY: The provider is live and the range is validated by the C adapter.
        let map = unsafe { nvd_xnu_bar_map_range_uncached(self.0.as_ptr(), bar, offset, bytes) };
        NonNull::new(map)
            .map(Bar)
            .ok_or(NvStatus::INSUFFICIENT_RESOURCES)
    }

    pub fn allocate_dma(
        self,
        bytes: u64,
        alignment: u64,
        scatter: bool,
    ) -> Result<DmaMemory, NvStatus> {
        let mut info = DmaInfo {
            handle: ptr::null_mut(),
            cpu: ptr::null_mut(),
            iova: 0,
        };
        // SAFETY: On the x86_64 kernel target the sizes fit size_t. The live
        // provider and writable info are valid for this synchronous call.
        let ok = unsafe {
            nvd_xnu_dma_alloc(
                self.0.as_ptr(),
                bytes as usize,
                alignment as usize,
                scatter,
                &mut info,
            )
        };
        check(ok, NvStatus::INSUFFICIENT_RESOURCES)?;
        Ok(DmaMemory { info, bytes })
    }
}

pub(crate) struct Bar(NonNull<c_void>);

impl Bar {
    pub fn read32(&self, offset: u64) -> Result<u32, NvStatus> {
        let mut value = 0;
        // SAFETY: The map and output are live. The C shim checks range and alignment.
        let ok = unsafe { nvd_xnu_mmio_read32(self.0.as_ptr(), offset, &mut value) };
        check(ok, NvStatus::INVALID_ARGUMENT)?;
        Ok(value)
    }

    pub fn write32(&mut self, offset: u64, value: u32) -> Result<(), NvStatus> {
        // SAFETY: The map is live. The C shim checks range and alignment.
        let ok = unsafe { nvd_xnu_mmio_write32(self.0.as_ptr(), offset, value) };
        check(ok, NvStatus::INVALID_ARGUMENT)
    }
}

impl Drop for Bar {
    fn drop(&mut self) {
        // SAFETY: This Bar owns the reference returned by the C mapping shim.
        unsafe { nvd_xnu_bar_unmap(self.0.as_ptr()) };
    }
}

pub(crate) struct DmaMemory {
    info: DmaInfo,
    bytes: u64,
}

impl DmaMemory {
    pub fn cpu_token(&self) -> u64 {
        self.info.cpu as u64
    }
    pub fn iova(&self) -> u64 {
        self.info.iova
    }

    pub fn physical_address(&self) -> Result<u64, NvStatus> {
        let mut base = 0;
        // SAFETY: The prepared DMA handle is owned here and base is writable.
        let ok = unsafe { nvd_xnu_dma_physical(self.info.handle, &mut base) };
        check(ok, NvStatus::INVALID_DATA)?;
        Ok(base)
    }

    fn range(&self, offset: u64, bytes: usize) -> Result<*mut u8, NvStatus> {
        if offset
            .checked_add(bytes as u64)
            .is_none_or(|end| end > self.bytes)
        {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        Ok(self.info.cpu.wrapping_add(offset as usize))
    }

    pub fn read(&self, offset: u64, out: &mut [u8]) -> Result<(), NvStatus> {
        let source = self.range(offset, out.len())?;
        // SAFETY: Range validation and the owned DMA handle keep source valid.
        // The CPU takes ownership of message pages after reading the producer index.
        unsafe { ptr::copy_nonoverlapping(source, out.as_mut_ptr(), out.len()) };
        Ok(())
    }

    pub fn write(&self, offset: u64, source: &[u8]) -> Result<(), NvStatus> {
        let dest = self.range(offset, source.len())?;
        // SAFETY: The owned range is distinct from source. Staging and the
        // command ring protocol reserve this range for the CPU during the copy.
        unsafe { ptr::copy_nonoverlapping(source.as_ptr(), dest, source.len()) };
        Ok(())
    }

    pub fn read32(&self, offset: u64) -> Result<u32, NvStatus> {
        let mut value = 0;
        // SAFETY: The DMA handle and output are live. The C shim validates the offset.
        let ok = unsafe { nvd_xnu_dma_read32(self.info.handle, offset, &mut value) };
        check(ok, NvStatus::INVALID_ARGUMENT)?;
        Ok(value)
    }

    pub fn write32(&self, offset: u64, value: u32) -> Result<(), NvStatus> {
        // SAFETY: The DMA handle is live. The C shim validates the offset.
        let ok = unsafe { nvd_xnu_dma_write32(self.info.handle, offset, value) };
        check(ok, NvStatus::INVALID_ARGUMENT)
    }

    pub fn segment(&self, offset: u64) -> Result<PageRun, NvStatus> {
        let (mut iova, mut bytes) = (0, 0);
        // SAFETY: The DMA command is prepared, used by this worker alone and has valid outputs.
        let ok = unsafe { nvd_xnu_dma_segment(self.info.handle, offset, &mut iova, &mut bytes) };
        check(ok, NvStatus::INVALID_DATA)?;
        Ok(PageRun::new(iova, bytes))
    }

    pub fn quarantine(&self) {
        // SAFETY: This wrapper owns the prepared mapping and marks it before
        // dropping. The C shim leaves the descriptor and command live.
        unsafe { nvd_xnu_dma_quarantine(self.info.handle) };
    }
}

impl Drop for DmaMemory {
    fn drop(&mut self) {
        // SAFETY: This wrapper owns the DMA handle. The boot lifecycle only
        // releases it after quiescence or marks it quarantined before drop.
        unsafe { nvd_xnu_dma_free(self.info.handle) };
    }
}

pub(crate) fn io_fence() {
    // SAFETY: This primitive only orders the calling CPU's memory accesses.
    unsafe { nvd_xnu_io_fence() };
}

pub(crate) fn now_ns() -> u64 {
    // SAFETY: The uptime clock takes no external pointers.
    unsafe { nvd_xnu_now_ns() }
}

pub(crate) fn process_id() -> u32 {
    // SAFETY: This pointer-free shim returns the current XNU process ID.
    unsafe { nvd_xnu_process_id() }
}

pub(crate) fn delay_us(us: u32) {
    // SAFETY: This runs on the sleepable boot/stop path, outside interrupt context.
    unsafe { nvd_xnu_delay_us(us) };
}

pub(crate) fn sleep_ms(ms: u32) {
    // SAFETY: This runs on the boot/stop path without a held IOKit lock.
    unsafe { nvd_xnu_sleep_ms(ms) };
}

pub(crate) fn log(args: fmt::Arguments<'_>) {
    struct Line {
        bytes: [u8; 256],
        len: usize,
    }
    impl Write for Line {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            let len = (self.bytes.len() - self.len).min(text.len());
            self.bytes[self.len..self.len + len].copy_from_slice(&text.as_bytes()[..len]);
            self.len += len;
            Ok(())
        }
    }
    let mut line = Line {
        bytes: [0; 256],
        len: 0,
    };
    let _ = line.write_fmt(args);
    // SAFETY: line's initialized bytes live for the synchronous log call.
    unsafe { nvd_xnu_log(line.bytes.as_ptr(), line.len) };
}

struct KernelSession {
    gsp: Session<XnuIo, XnuDma>,
    display: Option<Box<DisplaySession<DmaMemory>>>,
    accel: AccelMaps<SystemBuffer>,
}
static DMA_QUARANTINED: AtomicBool = AtomicBool::new(false);

fn log_failure(err: Failure) {
    if err.quarantined {
        DMA_QUARANTINED.store(true, Ordering::Release);
    }
    log(format_args!(
        "TU106 {:?} failed (status={:#x}, cleanup={:?}, DMA quarantined={})",
        err.stage,
        err.status.0,
        err.cleanup_status.map(|s| s.0),
        err.quarantined,
    ));
}

#[unsafe(no_mangle)]
extern "C" fn nvd_rust_probe(pci: *mut c_void, inventory: *mut *mut c_void) -> bool {
    let Some(pci) = NonNull::new(pci) else {
        return false;
    };
    if inventory.is_null() {
        return false;
    }
    let mut io = XnuIo {
        device: Device(pci),
        bar0: None,
        bar1: None,
    };
    match hal_pci::probe(&mut io) {
        Ok(probe) => {
            let product = hardware::product(probe.device, probe.subvendor, probe.subdevice)
                .map_or("TU106", |product| product.name);
            log(format_args!(
                "PCI {:04x}:{:04x} {} chip={:?}",
                probe.vendor,
                probe.device,
                product,
                probe.boot.map(|id| id.chip_id)
            ));
            let Some(record) = try_box(Inventory::new(probe, &io.device.pci_info())) else {
                return false;
            };
            // SAFETY: NVDCore supplies its writable inventory slot and owns
            // the retained record until nvd_rust_inventory_free.
            unsafe { inventory.write(Box::into_raw(record).cast()) };
            true
        }
        Err(status) => {
            log(format_args!(
                "PCI/BAR0 probe failed (status={:#x})",
                status.0
            ));
            false
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvd_rust_inventory_free(inventory: *mut c_void) {
    if !inventory.is_null() {
        // SAFETY: NVDCore frees its unique inventory after removing its clients.
        drop(unsafe { Box::from_raw(inventory.cast::<Inventory>()) });
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvd_rust_bringup(
    pci: *mut c_void,
    level: u8,
    firmware: *const u8,
    bytes: usize,
    out: *mut *mut c_void,
) -> bool {
    let Some(pci) = NonNull::new(pci) else {
        return false;
    };
    if out.is_null()
        || firmware.is_null()
        || bytes == 0
        || bytes > MAX_FIRMWARE_BYTES
        || !(1..=9).contains(&level)
    {
        return false;
    }
    // SAFETY: The IOKit worker passes a writable session slot and owns it for this call.
    unsafe { out.write(ptr::null_mut()) };
    if DMA_QUARANTINED.load(Ordering::Acquire) {
        log(format_args!(
            "TU106 boot blocked by a quarantined DMA mapping"
        ));
        return false;
    }

    // Reserve the session's storage before any hardware handoff.
    let Some(mut slot) = try_box(MaybeUninit::<KernelSession>::uninit()) else {
        return false;
    };
    // SAFETY: The IOKit worker owns the immutable OSData buffer throughout
    // this call. Its checked size is bounded well below isize::MAX.
    let image = unsafe { slice::from_raw_parts(firmware, bytes) };
    let device = Device(pci);
    let result = gsp_boot::bring_up(
        XnuIo {
            device,
            bar0: None,
            bar1: None,
        },
        XnuDma::new(device),
        level,
        true,
        image,
    );
    match result {
        Ok(mut outcome) => {
            // For a live session NVDCore logs readiness after the BAR1 handoff.
            if let Some(info) = outcome.info.filter(|_| outcome.session.is_none()) {
                log(format_args!(
                    "TU106 GSP ready, client VRAM {:#x}..={:#x}, level {}",
                    info.heap_base, info.heap_limit, level
                ));
            }
            if let Some(mut gsp) = outcome.session.take() {
                if let Err(error) = gsp.prepare_gpu_heap() {
                    log(format_args!(
                        "GPU VM heap unavailable ({:#x}); display keeps the original heap",
                        error.0
                    ));
                }
                slot.write(KernelSession {
                    gsp,
                    display: None,
                    accel: AccelMaps::new(),
                });
                // SAFETY: The initialized session is uniquely passed to the
                // worker, which calls nvd_rust_stop exactly once after joining.
                unsafe { out.write(Box::into_raw(slot).cast()) };
            }
            true
        }
        Err(err) => {
            log_failure(err);
            false
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvd_rust_start_display(session: *mut c_void) -> bool {
    // SAFETY: The boot worker exclusively owns the valid session until it is
    // published to user clients. The pointer is optional.
    let Some(session) = (unsafe { session.cast::<KernelSession>().as_mut() }) else {
        return false;
    };
    if session.display.is_some() {
        return false;
    }
    let Some(mut display) = try_box(DisplaySession::new()) else {
        log(format_args!(
            "Stage 2 display failed to allocate session state"
        ));
        return false;
    };
    let ready = match display.start(&mut session.gsp) {
        Ok(()) => {
            if let Some(active) = display.active() {
                log(format_args!(
                    "Stage 2 display ready, connector {:#x} {:?}, {}x{} at {} mHz, stride {}",
                    active.display_id,
                    active.protocol,
                    active.timing.horizontal.active,
                    active.timing.vertical.active,
                    active.timing.refresh_millihz().unwrap_or(0),
                    active.pitch_bytes,
                ));
            }
            true
        }
        Err(error) => {
            log(format_args!("Stage 2 display failed at {error}"));
            false
        }
    };
    // Partial setup may already expose DMA to the display engine.
    session.display = Some(display);
    ready
}

#[unsafe(no_mangle)]
extern "C" fn nvd_rust_poll_display(session: *mut c_void) -> DisplayPoll {
    use crate::display::Hotplug;

    // SAFETY: The caller holds the NVDCore lock, which serializes access to
    // the published session and protects it from teardown.
    let Some(session) = (unsafe { session.cast::<KernelSession>().as_mut() }) else {
        return DisplayPoll::Stopped;
    };
    let Some(display) = session.display.as_mut() else {
        return DisplayPoll::Stopped;
    };
    // Result constants match nvd_rust.h.
    match display.poll_hotplug(&mut session.gsp) {
        Hotplug::Unchanged => DisplayPoll::Unchanged,
        Hotplug::Disconnected => {
            log(format_args!("Stage 2 display disconnected"));
            DisplayPoll::Withdraw
        }
        Hotplug::Ready => {
            log(format_args!("Stage 2 display ready after hot-plug"));
            DisplayPoll::Ready
        }
        Hotplug::Failed(error) => {
            log(format_args!("Stage 2 display hot-plug failed at {error}"));
            DisplayPoll::Withdraw
        }
        Hotplug::ProbeFailed(error) => {
            log(format_args!(
                "Stage 2 display hot-plug poll stopped at {}",
                crate::display::StartError::Rm(error)
            ));
            DisplayPoll::Stopped
        }
        Hotplug::Stopped => DisplayPoll::Stopped,
    }
}

// Kept in sync with nvd_rust.h. A failed reconnect also withdraws scanout.
#[repr(u32)]
enum DisplayPoll {
    Unchanged,
    Withdraw,
    Ready,
    Stopped,
}

#[unsafe(no_mangle)]
extern "C" fn nvd_rust_display_diagnostics(
    session: *const c_void,
    bytes: *mut *const u8,
    length: *mut usize,
) -> bool {
    if bytes.is_null() || length.is_null() {
        return false;
    }
    // SAFETY: NVDCore holds its session lock throughout this call and the
    // synchronous copy of the returned bytes into an OSData property.
    let Some(session) = (unsafe { session.cast::<KernelSession>().as_ref() }) else {
        return false;
    };
    let Some(display) = session.display.as_ref() else {
        return false;
    };
    let data = display.diagnostics();
    // SAFETY: C++ supplies writable, aligned outputs disjoint from the session.
    unsafe {
        bytes.write(data.as_ptr());
        length.write(data.len());
    }
    !data.is_empty()
}

#[unsafe(no_mangle)]
extern "C" fn nvd_rust_metal_ready(session: *const c_void) -> bool {
    // SAFETY: NVDCore holds its session lock for the whole read. A null
    // pointer means that firmware has not published a session yet.
    let Some(session) = (unsafe { session.cast::<KernelSession>().as_ref() }) else {
        return false;
    };
    session.gsp.metal_memory_ready()
        && session
            .display
            .as_ref()
            .is_some_and(|d| d.desktop_scanout_ready())
}

#[unsafe(no_mangle)]
extern "C" fn nvd_rust_display_scanout(
    session: *const c_void,
    out: *mut DisplayInfo,
    edid: *mut u8,
    capacity: usize,
) -> bool {
    if out.is_null() || (edid.is_null() && capacity != 0) {
        return false;
    }
    // SAFETY: NVDCore owns the session or holds its lock for this read.
    let Some(session) = (unsafe { session.cast::<KernelSession>().as_ref() }) else {
        return false;
    };
    let Some(display) = session.display.as_ref() else {
        return false;
    };
    let (Some(info), Some(active)) = (display.info(), display.active()) else {
        return false;
    };
    let data = active.edid.as_bytes();
    if !edid.is_null() {
        if capacity < data.len() {
            return false;
        }
        // SAFETY: C++ provides a writable EDID buffer disjoint from the
        // session and info. The copy length is checked against its capacity.
        unsafe { ptr::copy_nonoverlapping(data.as_ptr(), edid, data.len()) };
    }
    // SAFETY: The caller supplies a writable, aligned NvdDisplayInfo.
    unsafe { out.write(info) };
    true
}

#[unsafe(no_mangle)]
extern "C" fn nvd_rust_display_modes(
    session: *const c_void,
    modes: *mut DisplayModeInfo,
    capacity: usize,
) -> usize {
    if modes.is_null() && capacity != 0 {
        return 0;
    }
    // SAFETY: NVDCore holds its lock for this read.
    let Some(session) = (unsafe { session.cast::<KernelSession>().as_ref() }) else {
        return 0;
    };
    let Some(display) = session.display.as_ref() else {
        return 0;
    };
    let list = display.available_modes();
    let count = list.len().min(capacity);
    if count != 0 {
        // SAFETY: Caller provides a writable array of at least `capacity` elements.
        unsafe { ptr::copy_nonoverlapping(list.as_ptr(), modes, count) };
    }
    count
}

#[unsafe(no_mangle)]
extern "C" fn nvd_rust_set_display_mode(
    session: *mut c_void,
    width: u32,
    height: u32,
    refresh_millihz: u32,
) -> bool {
    // SAFETY: NVDCore holds its session lock for the entire modeset.
    let Some(session) = (unsafe { session.cast::<KernelSession>().as_mut() }) else {
        return false;
    };
    let Some(display) = session.display.as_mut() else {
        return false;
    };
    match display.set_mode(&mut session.gsp, width, height, refresh_millihz) {
        Ok(()) => {
            log(format_args!(
                "Stage 2 modeset succeeded: {}x{} @ {} mHz",
                width, height, refresh_millihz
            ));
            true
        }
        Err(error) => {
            log(format_args!(
                "Stage 2 modeset {}x{} @ {} mHz failed: {error}",
                width, height, refresh_millihz
            ));
            false
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvd_rust_stop(session: *mut c_void) {
    if !session.is_null() {
        // SAFETY: The worker hands over its unique session, allocated with this
        // layout, once. C++ holds the PCI provider until this call returns.
        let session = unsafe { Box::from_raw(session.cast::<KernelSession>()) };
        let KernelSession {
            mut gsp,
            mut display,
            mut accel,
        } = *session;
        if gsp.with_gpu(|state, io| accel.close(state, io)).is_err() {
            DMA_QUARANTINED.store(true, Ordering::Release);
            log(format_args!(
                "IOAccel descriptor DMA quarantined after failed root FREE"
            ));
        }
        let display_cleanup = display
            .as_mut()
            .map_or(Ok(()), |display| display.close(&mut gsp));
        if let Err(status) = display_cleanup {
            log(format_args!(
                "Stage 2 display FREE failed ({:#x})",
                status.0
            ));
        }
        let gsp_cleanup = gsp.stop();
        if (display_cleanup.is_err() || gsp_cleanup.is_err())
            && display.as_ref().is_some_and(|display| display.quarantine())
        {
            // A later boot re-enables bus mastering before display takeover.
            DMA_QUARANTINED.store(true, Ordering::Release);
            log(format_args!("Stage 2 display DMA quarantined"));
        }
        match gsp_cleanup {
            Ok(()) => log(format_args!("TU106 GSP teardown completed")),
            Err(err) => log_failure(err),
        }
    }
}

struct XnuClientMemory(NonNull<c_void>);
struct SystemBuffer(NonNull<c_void>);

impl Pin for SystemBuffer {
    fn segment(&self, offset: u64) -> Result<(u64, u64), NvStatus> {
        let (mut address, mut bytes) = (0, 0);
        // SAFETY: This handle owns a prepared IODMACommand, serialized by
        // NVDCore's lock. Both segment outputs are valid for this call.
        let ok = unsafe { nvd_xnu_dma_segment(self.0.as_ptr(), offset, &mut address, &mut bytes) };
        check(ok, NvStatus::INVALID_DATA)?;
        Ok((address, bytes))
    }

    fn quarantine(&self) {
        // SAFETY: Mark the owned DMA handle before the final release.
        unsafe { nvd_xnu_dma_quarantine(self.0.as_ptr()) };
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvd_rust_accel_map(
    session: *mut c_void,
    accelerator: usize,
    task: usize,
    dma: *mut c_void,
    address: u64,
    length: u64,
    read_only: bool,
) -> u64 {
    let Some(pin) = NonNull::new(dma).map(SystemBuffer) else {
        return 0;
    };
    // SAFETY: NVDCore owns the session lock and transfers one prepared
    // reference to pin. Neither identity argument is dereferenced.
    let Some(session) = (unsafe { session.cast::<KernelSession>().as_mut() }) else {
        return 0;
    };
    session
        .gsp
        .with_gpu(|state, io| {
            session.accel.map(
                state,
                io,
                (accelerator, task),
                pin,
                address,
                length,
                read_only,
            )
        })
        .unwrap_or(0)
}

#[unsafe(no_mangle)]
extern "C" fn nvd_rust_accel_unmap(
    session: *mut c_void,
    accelerator: usize,
    task: usize,
    token: u64,
) -> bool {
    // SAFETY: NVDCore holds the session lock through invalidation and retirement.
    let Some(session) = (unsafe { session.cast::<KernelSession>().as_mut() }) else {
        return false;
    };
    session
        .gsp
        .with_gpu(|state, io| session.accel.unmap(state, io, (accelerator, task), token))
        .is_ok()
}

impl Clone for SystemBuffer {
    fn clone(&self) -> Self {
        // SAFETY: This object owns a prepared DMA handle; NVDCore serializes
        // clones and drops, including its descriptor and mapper reference count.
        unsafe { nvd_xnu_uc_retain_buffer(self.0.as_ptr()) };
        Self(self.0)
    }
}

impl Drop for SystemBuffer {
    fn drop(&mut self) {
        // SAFETY: Every SystemBuffer owns one reference to the prepared DMA handle.
        unsafe { nvd_xnu_uc_release_buffer(self.0.as_ptr()) };
    }
}

struct XnuClientMapping {
    owner: NonNull<c_void>,
    memory: NonNull<c_void>,
}

impl Drop for XnuClientMapping {
    fn drop(&mut self) {
        // SAFETY: Each mapping owns one reference. Its NVDUserClient is live
        // and serializes mapping lookup and retirement with dispatch.
        unsafe { nvd_xnu_uc_release_mapping(self.owner.as_ptr(), self.memory.as_ptr()) };
    }
}

impl ClientMemory for XnuClientMemory {
    type Buffer = SystemBuffer;
    type Mapping = XnuClientMapping;

    fn allocate(&self, bytes: u64) -> Result<SystemBuffer, nvd_uapi::NvStatus> {
        // SAFETY: The dispatcher bounds bytes to a nonzero, page-aligned size.
        let memory = unsafe { nvd_xnu_uc_allocate_system(self.0.as_ptr(), bytes) };
        NonNull::new(memory)
            .map(SystemBuffer)
            .ok_or(nvd_uapi::NvStatus::INSUFFICIENT_RESOURCES)
    }

    fn map(
        &self,
        buffer: &SystemBuffer,
        offset: u64,
        bytes: u64,
    ) -> Result<XnuClientMapping, nvd_uapi::NvStatus> {
        // SAFETY: The owner and buffer are live, and the dispatcher checked
        // offset and bytes against this descriptor's allocation.
        let memory =
            unsafe { nvd_xnu_uc_create_mapping(self.0.as_ptr(), buffer.0.as_ptr(), offset, bytes) };
        let memory = NonNull::new(memory).ok_or(nvd_uapi::NvStatus::INSUFFICIENT_RESOURCES)?;
        Ok(XnuClientMapping {
            owner: self.0,
            memory,
        })
    }

    fn map_physical(
        &self,
        physical: u64,
        bytes: u64,
    ) -> Result<XnuClientMapping, nvd_uapi::NvStatus> {
        // SAFETY: rm_dispatch restricts this to the fixed TU106 doorbell window
        // inside this provider's BAR0. The returned descriptor is uniquely owned.
        let memory = unsafe { nvd_xnu_uc_map_physical(self.0.as_ptr(), physical, bytes) };
        Ok(XnuClientMapping {
            owner: self.0,
            memory: NonNull::new(memory).ok_or(nvd_uapi::NvStatus::INSUFFICIENT_RESOURCES)?,
        })
    }

    fn surface_pages(
        &self,
        buffer: &SystemBuffer,
        bytes: u64,
    ) -> Result<alloc::vec::Vec<u64>, nvd_uapi::NvStatus> {
        crate::gpu_rm::accel_maps::pages(buffer, bytes).map_err(|err| nvd_uapi::NvStatus(err.0))
    }

    fn dma_pages(
        &self,
        buffer: &SystemBuffer,
        offset: u64,
        bytes: u64,
    ) -> Result<alloc::vec::Vec<u64>, nvd_uapi::NvStatus> {
        if offset % 4096 != 0 || bytes % 4096 != 0 {
            return Err(nvd_uapi::NvStatus::INVALID_LIMIT);
        }
        let end = offset
            .checked_add(bytes)
            .ok_or(nvd_uapi::NvStatus::INVALID_LIMIT)?;
        let count = usize::try_from(bytes / 4096).map_err(|_| nvd_uapi::NvStatus::INVALID_LIMIT)?;
        let mut pages = alloc::vec::Vec::new();
        pages
            .try_reserve_exact(count)
            .map_err(|_| nvd_uapi::NvStatus::INSUFFICIENT_RESOURCES)?;
        let mut cursor = offset;
        while cursor < end {
            let mut iova = 0;
            let mut available = 0;
            // SAFETY: SystemBuffer owns a prepared DMA handle. Dispatch checked
            // [offset, offset + bytes) against its owned allocation.
            let ok = unsafe {
                nvd_xnu_dma_segment(buffer.0.as_ptr(), cursor, &mut iova, &mut available)
            };
            if !ok || available == 0 || available % 4096 != 0 || iova % 4096 != 0 {
                return Err(nvd_uapi::NvStatus::INVALID_ADDRESS);
            }
            let take = available.min(end - cursor);
            let seg_pages = (take / 4096) as usize;
            for page in 0..seg_pages {
                pages.push(iova + page as u64 * 4096);
            }
            cursor += take;
        }
        Ok(pages)
    }
}

type KernelClient = Client<XnuClientMemory>;

#[unsafe(no_mangle)]
extern "C" fn nvd_rust_uc_inline_limit() -> usize {
    IOKIT_MAX_INLINE_STRUCT
}

#[unsafe(no_mangle)]
extern "C" fn nvd_rust_uc_plan(
    selector: u32,
    input: *const u8,
    input_bytes: usize,
    scalars: *const u64,
    scalar_count: usize,
    output_capacity: usize,
    scalar_capacity: usize,
    layout: *mut CallLayout,
) -> u32 {
    let Ok(selector) = NvdSelector::try_from(selector) else {
        return CallError::Unsupported as u32;
    };
    if layout.is_null()
        || (input.is_null() && input_bytes != 0)
        || input_bytes > IOKIT_MAX_INLINE_STRUCT
        || (scalars.is_null() && scalar_count != 0)
        || scalar_count > 2
    {
        return CallError::BadArgument as u32;
    }
    let input = if input_bytes == 0 {
        &[]
    } else {
        // SAFETY: C++ passes a readable bounded kernel input range, never a user VA.
        unsafe { slice::from_raw_parts(input, input_bytes) }
    };
    let scalars = if scalar_count == 0 {
        &[]
    } else {
        // SAFETY: IOKit owns the aligned kernel scalar input array during dispatch.
        unsafe { slice::from_raw_parts(scalars, scalar_count) }
    };
    match rm_dispatch::plan(selector, input, scalars, output_capacity, scalar_capacity) {
        Ok(value) => {
            // SAFETY: C++ provides an aligned, uniquely writable layout output.
            unsafe { layout.write(value) };
            0
        }
        Err(error) => error as u32,
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvd_rust_uc_create(owner: *mut c_void) -> *mut c_void {
    NonNull::new(owner)
        .and_then(|owner| try_box(Client::new(XnuClientMemory(owner))))
        .map_or(ptr::null_mut(), |client| Box::into_raw(client).cast())
}

#[unsafe(no_mangle)]
extern "C" fn nvd_rust_uc_import_surface(
    client: *mut c_void,
    root: u32,
    device: u32,
    memory: u32,
    dma: *mut c_void,
    bytes: u64,
) -> u32 {
    // Take ownership first so rejection also releases the pin and surface lease.
    let Some(pin) = NonNull::new(dma).map(SystemBuffer) else {
        return CallError::BadArgument as u32;
    };
    // SAFETY: The queue proxy holds NVDCore's device lock and owns this live
    // client exclusively until the platform call returns.
    let Some(client) = (unsafe { client.cast::<KernelClient>().as_mut() }) else {
        return CallError::BadArgument as u32;
    };
    match client.import_surface(root, device, memory, pin, bytes) {
        Ok(()) => 0,
        Err(nvd_uapi::NvStatus::INSUFFICIENT_RESOURCES) => CallError::NoSpace as u32,
        Err(_) => CallError::BadArgument as u32,
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvd_rust_uc_close(client: *mut c_void, session: *mut c_void) {
    if !client.is_null() {
        // SAFETY: NVDUserClient hands over its unique box once, under the device lock.
        let mut client = unsafe { Box::from_raw(client.cast::<KernelClient>()) };
        // SAFETY: NVDCore's device lock protects this optional live session.
        let firmware = unsafe { session.cast::<KernelSession>().as_mut() }
            .map(|session| &mut session.gsp as &mut dyn FirmwareControl);
        if !client.close_gpu(firmware) {
            client.revoke_cpu_mappings();
            log(format_args!(
                "GPU client close could not confirm FREE; retaining client mappings"
            ));
            core::mem::forget(client);
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvd_rust_uc_mapping_cache(client: *const c_void, cookie: u32) -> u32 {
    // SAFETY: The device lock holds this Client alive for mapping lookup.
    unsafe { client.cast::<KernelClient>().as_ref() }
        .map_or(0, |client| client.mapping_cache(cookie))
}

#[unsafe(no_mangle)]
extern "C" fn nvd_rust_uc_dispatch(
    client: *mut c_void,
    inventory: *const c_void,
    session: *mut c_void,
    selector: u32,
    header: *mut u8,
    header_bytes: usize,
    params: *mut u8,
    params_bytes: usize,
    output_scalars: *mut u64,
    scalar_count: usize,
    copy_params: *mut bool,
) -> u32 {
    let Ok(selector) = NvdSelector::try_from(selector) else {
        return CallError::Unsupported as u32;
    };
    if client.is_null()
        || inventory.is_null()
        || header.is_null()
        || header_bytes > IOKIT_MAX_INLINE_STRUCT
        || (params.is_null() && params_bytes != 0)
        || params_bytes > nv_core::rmapi::node::MAX_PARAMS
        || (output_scalars.is_null() && scalar_count != 0)
        || scalar_count > 4
        || copy_params.is_null()
    {
        return CallError::BadArgument as u32;
    }
    // SAFETY: NVDCore's lock protects the live inventory, connection and
    // optional session. They are distinct Rust allocations.
    let (mut inventory, client, session) = unsafe {
        (
            *inventory.cast::<Inventory>(),
            &mut *client.cast::<KernelClient>(),
            session.cast::<KernelSession>().as_mut(),
        )
    };
    let firmware = session.map(|session| {
        inventory.gsp = Some(session.gsp.static_info);
        &mut session.gsp as &mut dyn FirmwareControl
    });
    // SAFETY: The C++ adapter supplies nonoverlapping writable kernel input/
    // output buffers whose lengths were checked by nvd_rust_uc_plan.
    let header = unsafe { slice::from_raw_parts_mut(header, header_bytes) };
    let params = if params_bytes == 0 {
        &mut []
    } else {
        // SAFETY: Same buffer contract as header above, including disjointness.
        unsafe { slice::from_raw_parts_mut(params, params_bytes) }
    };
    let output_scalars = if scalar_count == 0 {
        &mut []
    } else {
        // SAFETY: IOKit supplies a writable aligned array separate from both structs.
        unsafe { slice::from_raw_parts_mut(output_scalars, scalar_count) }
    };
    match client.dispatch(
        selector,
        &inventory,
        firmware,
        header,
        params,
        output_scalars,
    ) {
        Ok(copy) => {
            // SAFETY: C++ supplies a writable bool for this call only.
            unsafe { copy_params.write(copy) };
            0
        }
        Err(error) => error as u32,
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvd_rust_uc_decode_cookie(cookie: u32) -> u32 {
    match NvdMemoryCookie::from_raw(cookie) {
        None => 0,
        Some(NvdMemoryCookie::MapSlot(_)) => 1,
        Some(NvdMemoryCookie::EventQueue) => 2,
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvd_rust_uc_mapping(
    client: *const c_void,
    cookie: u32,
    read_only: *mut bool,
) -> *mut c_void {
    if client.is_null() || read_only.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: The caller holds the device lock and retains any returned
    // descriptor before releasing the lock.
    let client = unsafe { &*client.cast::<KernelClient>() };
    let Some((mapping, ro)) = client.mapping(cookie) else {
        return ptr::null_mut();
    };
    // SAFETY: The caller provides a writable bool for this call only.
    unsafe { read_only.write(ro) };
    mapping.memory.as_ptr()
}

#[unsafe(no_mangle)]
extern "C" fn nvd_rust_uc_is_event_notification(kind: u32) -> bool {
    kind == NVD_NOTIFY_TYPE_EVENT
}
