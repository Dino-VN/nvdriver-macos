use alloc::vec::Vec;
use nv_core::gpu::chip_arch::BootId;
use nv_core::gpu::ga10x_gsp::{self as wire, FwsecV2};
use nv_core::gpu::gsp_image::GspFirmware;
use nv_core::gpu::registers::RegisterIo;
use nv_core_abi::NvStatus;

use crate::hal_dma::{BootDma, DmaPool};
use crate::hal_pci::PciIo;

pub(crate) const MAX_FIRMWARE_BYTES: usize = 64 << 20;
// reference/nvdriver/src/nvidia/kernel/ga10x_gsp.rs: vbios_load.
const PROM: u32 = 0x30_0000;
const PROM_BYTES: usize = 0x10_0000;
const PCI_ROM_SHADOW: u32 = 0x50;
const ROM_SHADOW_ENABLED: u32 = 1;

pub(crate) fn invalid_data(_: wire::Error) -> NvStatus {
    NvStatus::INVALID_DATA
}

pub(crate) fn workspace(bytes: usize) -> Result<Vec<u8>, NvStatus> {
    let mut out = Vec::new();
    out.try_reserve_exact(bytes)
        .map_err(|_| NvStatus::INSUFFICIENT_RESOURCES)?;
    out.resize(bytes, 0);
    Ok(out)
}

pub(crate) struct Firmware<'a> {
    pub image: &'a [u8],
    pub signature: &'a [u8],
}

impl<'a> Firmware<'a> {
    pub fn parse(bytes: &'a [u8], boot: BootId) -> Result<Self, NvStatus> {
        if bytes.len() > MAX_FIRMWARE_BYTES {
            return Err(NvStatus::INVALID_DATA);
        }
        let elf = GspFirmware::parse(bytes).map_err(|_| NvStatus::INVALID_DATA)?;
        if !elf.validate_version("580.178.04") {
            return Err(NvStatus::INVALID_DATA);
        }
        let profile = boot.profile().ok_or(NvStatus::NOT_SUPPORTED)?;
        Ok(Self {
            image: elf
                .fwimage()
                .filter(|image| !image.is_empty())
                .ok_or(NvStatus::INVALID_DATA)?,
            signature: elf
                .signature_for(&profile, false)
                .filter(|signature| !signature.is_empty())
                .ok_or(NvStatus::INVALID_DATA)?,
        })
    }
}

pub(crate) fn read_vbios(io: &mut (impl PciIo + RegisterIo)) -> Result<Vec<u8>, NvStatus> {
    let mut rom = workspace(PROM_BYTES)?;
    let shadow = io.config_read32(PCI_ROM_SHADOW);
    if shadow == u32::MAX {
        return Err(NvStatus::GPU_IS_LOST);
    }
    let change_shadow = shadow & ROM_SHADOW_ENABLED != 0;
    let result = (|| {
        if change_shadow {
            io.config_write32(PCI_ROM_SHADOW, shadow & !ROM_SHADOW_ENABLED);
            if io.config_read32(PCI_ROM_SHADOW) != shadow & !ROM_SHADOW_ENABLED {
                return Err(NvStatus::INVALID_STATE);
            }
        }
        for (i, word) in rom.chunks_exact_mut(4).enumerate() {
            word.copy_from_slice(&io.read32(PROM + (i * 4) as u32)?.to_le_bytes());
        }
        Ok(())
    })();
    if change_shadow {
        io.config_write32(PCI_ROM_SHADOW, shadow);
        if io.config_read32(PCI_ROM_SHADOW) != shadow {
            return Err(NvStatus::INVALID_STATE);
        }
    }
    result?;
    let base = wire::pci_rom_offset(|offset| wire::rd32(&rom, offset).unwrap_or(0), rom.len());
    rom.copy_within(base.., 0);
    rom.truncate(PROM_BYTES - base);
    Ok(rom)
}

pub(crate) fn stage_fwsec(
    dma: &mut DmaPool<impl BootDma>,
    rom: &[u8],
    desc: &FwsecV2,
    cmd: u32,
    frts_addr: u64,
) -> Result<[u8; wire::BL_DMEM_DESC_BYTES], NvStatus> {
    let code_bytes = u64::from(desc.code_bytes());
    let mut data = workspace(desc.data_bytes() as usize)?;
    let source =
        wire::span(rom, desc.rom_data as usize, desc.dmem_size as usize).map_err(invalid_data)?;
    let dmem =
        wire::span_mut(&mut data, desc.dmem_pa as usize, source.len()).map_err(invalid_data)?;
    dmem.copy_from_slice(source);
    wire::patch_fwsec_dmem(dmem, desc.interface, cmd, frts_addr).map_err(invalid_data)?;

    let code =
        wire::span(rom, desc.rom_code as usize, desc.imem_size as usize).map_err(invalid_data)?;
    let image = dma.allocate(code_bytes + data.len() as u64)?;
    dma.write(image, u64::from(desc.imem_ns_pa), code)?;
    dma.write(image, code_bytes, &data)?;
    let mut dmem_desc = [0; wire::BL_DMEM_DESC_BYTES];
    wire::write_bl_dmem_desc(
        &mut dmem_desc,
        image.address,
        image.address + code_bytes,
        desc,
    )
    .map_err(invalid_data)?;
    Ok(dmem_desc)
}

pub(crate) struct Booter {
    pub nonsecure: core::ops::Range<usize>,
    pub secure: core::ops::Range<usize>,
    pub data: core::ops::Range<usize>,
    pub image: Vec<u8>,
}

impl Booter {
    pub fn prepare(blob: &[u8]) -> Result<Self, NvStatus> {
        let booter = wire::parse_booter(blob).map_err(invalid_data)?;
        let ucode = booter.ucode;
        let image_len = ucode.image_len as usize;
        let mut image = workspace(image_len)?;
        image.copy_from_slice(
            wire::span(blob, booter.data_off as usize, image_len).map_err(invalid_data)?,
        );

        // reference/nvdriver/src/nvidia/kernel/ga10x_gsp.rs: tu_booter, SEC2 fuse value on Turing.
        let signature = ucode.signature_index(0).map_err(invalid_data)?;
        let sig_bytes = ucode.sig_size as usize;
        let sig_offset = booter.sigs_off as usize + signature as usize * sig_bytes;
        wire::span_mut(&mut image, ucode.sig_base_img as usize, sig_bytes)
            .map_err(invalid_data)?
            .copy_from_slice(wire::span(blob, sig_offset, sig_bytes).map_err(invalid_data)?);
        let range = |offset: u32, bytes: u32| {
            let start = offset as usize;
            let end = start + bytes as usize;
            (end <= image_len)
                .then_some(start..end)
                .ok_or(NvStatus::INVALID_DATA)
        };
        Ok(Self {
            nonsecure: range(booter.ns_off, booter.ns_size)?,
            secure: range(ucode.imem_base_img, ucode.imem_size)?,
            data: range(ucode.dmem_base_img, ucode.dmem_size)?,
            image,
        })
    }
}
