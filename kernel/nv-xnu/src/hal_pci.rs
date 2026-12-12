use nv_core::gpu::chip_arch::{ArchFamily, BootId, NV_PMC_BOOT_0, NV_PMC_BOOT_42};
use nv_core::gpu::ga10x_gsp::{SystemInfo, pci_config_mirror_for_family};
use nv_core::gpu::gsp_boot::GspFirmwareChipFamily;
use nv_core::gpu::registers::RegisterIo;
use nv_core::hardware;
use nv_core_abi::NvStatus;

use crate::hal_mmio::read_control;

// Apple Kernel.framework, IOKit/pci/IOPCIFamilyDefinitions.h.
pub(crate) const PCI_COMMAND: u32 = 0x04;
pub(crate) const PCI_MEMORY: u16 = 1 << 1;
pub(crate) const PCI_MASTER: u16 = 1 << 2;
const PCI_VENDOR: u32 = 0x00;
const PCI_DEVICE: u32 = 0x02;
const PCI_CLASS_REV: u32 = 0x08;
const PCI_BAR0: u32 = 0x10;
const PCI_SUBVENDOR: u32 = 0x2c;
const PCI_SUBDEVICE: u32 = 0x2e;

#[derive(Default)]
#[repr(C)]
pub(crate) struct PciInfo {
    pub bar0: u64,
    pub bar1: u64,
    pub bar3: u64,
    pub bdf: u64,
    pub page_size: u64,
    pub max_user_va: u64,
    pub link_cap: u32,
    pub behind_bridge: u8,
    pub flr_supported: u8,
    pub upstream_aspm: u8,
    pub function: u8,
    pub interrupt_line: u8,
    pub bar0_size: u64,
    pub bar1_size: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(C)]
pub(crate) struct BootConsole {
    pub bar1_offset: u64,
    pub width: u32,
    pub height: u32,
    pub row_bytes: u32,
}

pub(crate) trait PciIo {
    fn config_read16(&mut self, offset: u32) -> u16;
    fn config_read32(&mut self, offset: u32) -> u32;
    fn config_write32(&mut self, offset: u32, value: u32);
    fn memory_enable(&mut self, enable: bool) -> Result<(), NvStatus>;
    fn bus_master(&mut self, enable: bool) -> Result<(), NvStatus>;
    fn info(&mut self) -> PciInfo;
    fn boot_console_size(&mut self) -> Option<(u32, u32)>;
    fn boot_console_info(&mut self) -> Option<BootConsole>;
    fn map_bar0(&mut self) -> Result<(), NvStatus>;
    fn map_bar1(&mut self) -> Result<(), NvStatus>;
    fn map_bar1_range(&mut self, offset: u64, bytes: u64) -> Result<(), NvStatus> {
        let _ = (offset, bytes);
        self.map_bar1()
    }
    fn map_bar1_range_uncached(&mut self, offset: u64, bytes: u64) -> Result<(), NvStatus> {
        self.map_bar1_range(offset, bytes)
    }
    fn unmap_bar1(&mut self);
    fn bar1_read32(&mut self, offset: u64) -> Result<u32, NvStatus>;
    fn bar1_write32(&mut self, offset: u64, value: u32) -> Result<(), NvStatus>;
}

#[derive(Clone, Copy)]
pub(crate) struct Probe {
    pub vendor: u16,
    pub device: u16,
    pub subvendor: u16,
    pub subdevice: u16,
    pub revision: u8,
    pub command: u16,
    pub boot: Option<BootId>,
}

pub(crate) fn identify(io: &mut impl RegisterIo) -> Result<BootId, NvStatus> {
    let boot = BootId::decode(
        read_control(io, NV_PMC_BOOT_0)?,
        read_control(io, NV_PMC_BOOT_42)?,
    );
    if boot.arch_family() != Some(ArchFamily::Turing)
        || boot.implementation != 6
        || boot.boot0_arch != 0x160
        || boot.boot0_impl != 6
    {
        return Err(NvStatus::NOT_SUPPORTED);
    }
    Ok(boot)
}

pub(crate) fn probe(io: &mut (impl PciIo + RegisterIo)) -> Result<Probe, NvStatus> {
    let vendor = io.config_read16(PCI_VENDOR);
    let device = io.config_read16(PCI_DEVICE);
    let subvendor = io.config_read16(PCI_SUBVENDOR);
    let subdevice = io.config_read16(PCI_SUBDEVICE);
    let class_rev = io.config_read32(PCI_CLASS_REV);
    let command = io.config_read16(PCI_COMMAND);
    if command == u16::MAX || vendor == u16::MAX {
        return Err(NvStatus::GPU_IS_LOST);
    }
    if (vendor, device) != (0x10de, 0x1f08)
        || !hardware::pci_admitted(
            (class_rev >> 24) as u8,
            (class_rev >> 16) & 0xff,
            vendor,
            device,
            subvendor,
            subdevice,
        )
    {
        return Err(NvStatus::NOT_SUPPORTED);
    }
    let boot = if command & PCI_MEMORY != 0 {
        io.map_bar0()?;
        Some(identify(io)?)
    } else {
        None
    };
    Ok(Probe {
        vendor,
        device,
        subvendor,
        subdevice,
        revision: class_rev as u8,
        command,
        boot,
    })
}

pub(crate) fn system_info(io: &mut impl PciIo, gpu: Probe) -> SystemInfo {
    let pci = io.info();
    let (pci_config_mirror_base, pci_config_mirror_size) =
        pci_config_mirror_for_family(GspFirmwareChipFamily::Tu10x);
    SystemInfo {
        bar0: pci.bar0,
        bar1: pci.bar1,
        bar3: pci.bar3,
        bdf: pci.bdf,
        max_user_va: pci.max_user_va,
        pci_config_mirror_base,
        pci_config_mirror_size,
        vendor: gpu.vendor,
        device: gpu.device,
        subsystem_vendor: gpu.subvendor,
        subsystem_device: gpu.subdevice,
        revision: gpu.revision,
        behind_bridge: pci.behind_bridge != 0,
        flr_supported: pci.flr_supported != 0,
        bar0_64b: io.config_read32(PCI_BAR0) & 7 == 4,
        upstream_address_valid: pci.upstream_aspm & 0x80 != 0,
        upstream_l0s_unsupported: pci.upstream_aspm & 1 == 0,
        upstream_l1_unsupported: pci.upstream_aspm & 2 == 0,
        link_cap: pci.link_cap,
        host_page_size: pci.page_size,
        ..SystemInfo::default()
    }
}

#[cfg(not(test))]
impl PciIo for crate::ffi::XnuIo {
    fn config_read16(&mut self, offset: u32) -> u16 {
        self.device.config_read16(offset)
    }

    fn config_read32(&mut self, offset: u32) -> u32 {
        self.device.config_read32(offset)
    }

    fn config_write32(&mut self, offset: u32, value: u32) {
        self.device.config_write32(offset, value);
    }

    fn memory_enable(&mut self, enable: bool) -> Result<(), NvStatus> {
        self.device.memory_enable(enable)
    }

    fn bus_master(&mut self, enable: bool) -> Result<(), NvStatus> {
        self.device.bus_master(enable)
    }

    fn info(&mut self) -> PciInfo {
        self.device.pci_info()
    }

    fn boot_console_size(&mut self) -> Option<(u32, u32)> {
        self.device.boot_console_size()
    }

    fn boot_console_info(&mut self) -> Option<BootConsole> {
        self.device.boot_console_info()
    }

    fn map_bar0(&mut self) -> Result<(), NvStatus> {
        if self.bar0.is_none() {
            self.bar0 = Some(self.device.map_bar(0)?);
        }
        Ok(())
    }

    fn map_bar1(&mut self) -> Result<(), NvStatus> {
        if self.bar1.is_none() {
            self.bar1 = Some(self.device.map_bar(1)?);
        }
        Ok(())
    }

    fn map_bar1_range(&mut self, offset: u64, bytes: u64) -> Result<(), NvStatus> {
        self.bar1 = Some(self.device.map_bar_range(1, offset, bytes)?);
        Ok(())
    }

    fn map_bar1_range_uncached(&mut self, offset: u64, bytes: u64) -> Result<(), NvStatus> {
        self.bar1 = Some(self.device.map_bar_range_uncached(1, offset, bytes)?);
        Ok(())
    }

    fn unmap_bar1(&mut self) {
        self.bar1 = None;
    }

    fn bar1_read32(&mut self, offset: u64) -> Result<u32, NvStatus> {
        self.bar1
            .as_ref()
            .ok_or(NvStatus::INVALID_STATE)?
            .read32(offset)
    }

    fn bar1_write32(&mut self, offset: u64, value: u32) -> Result<(), NvStatus> {
        self.bar1
            .as_mut()
            .ok_or(NvStatus::INVALID_STATE)?
            .write32(offset, value)
    }
}
