use alloc::{vec, vec::Vec};
use core::cell::RefCell;
use std::{collections::BTreeMap, rc::Rc};

use nv_core::dma::{
    Backend, BackendError, Backing, CpuAccess, CpuAccessBackend, DeviceMapping, SystemMemoryBackend,
};
use nv_core::gpu::ga10x_gsp::{
    self as wire, GSP_PAGE, Queues, function, rd32, rd64, wr16, wr32, wr64,
};
use nv_core::gpu::gsp_boot::{GSP_FW_WPR_META_MAGIC, PageRun, riscv_reg};
use nv_core::gpu::gsp_rpc::GspAbiVersion::R580;
use nv_core::gpu::gsp_rpc::{RM_CONTROL_HEADER_BYTES, RmAllocHeader, RmControlHeader};
use nv_core::gpu::registers::RegisterIo;
use nv_core_abi::NvStatus;
use nv_display::modeset::{
    BackendError as DisplayBackendError, Channel, DisplayError, SubmitError,
};
use nv_display::pushbuf::{CORE_BAR0, RING_JUMP_TO_START, RING_PUT_LIMIT, WINDOW0_BAR0};
use nvd_uapi::{self as uapi, NvdSelector as Sel, WireStruct};

use crate::display::{DISPLAY_CLIENT, DisplayBuffer, DisplayDma, DisplaySession, StartError};
use crate::gsp_boot::{SYSMEM_FLUSH, Stage, bring_up};
use crate::gsp_queue::{DOORBELL, QUEUE_BYTES};
use crate::hal_dma::{BootDma, ScatterMemory};
use crate::hal_mmio::PDISP;
use crate::hal_pci::{BootConsole, PCI_COMMAND, PCI_MASTER, PCI_MEMORY, PciInfo, PciIo};
use crate::hal_time::Clock;
use crate::rm_dispatch::{self, CallError, Client, ClientMemory, FirmwareControl, Inventory};
use crate::tu106::{GSP, SEC2};

const PROM: u32 = 0x30_0000;
const PMC_ENABLE: u32 = 0x200;
const WPR_LO: u32 = riscv_reg::NV_PFB_PRI_MMU_WPR2_ADDR_LO;
const WPR_HI: u32 = riscv_reg::NV_PFB_PRI_MMU_WPR2_ADDR_HI;
const IMAGE_LEN: usize = (2 << 20) + 17;
const FR_HEADER: usize = wire::ELEMENT_HEADER_BYTES + wire::RPC_HEADER_BYTES;
const FB_BYTES: u64 = 6 << 30;

fn vbios_fixture() -> Vec<u8> {
    // PCI image -> BIT 'p' token -> Falcon ucode table -> FWSEC V2.
    let mut rom = vec![0; 0x1_0000];
    wr16(&mut rom, 0, 0xaa55).unwrap();
    wr16(&mut rom, 0x18, 0x40).unwrap();
    wr16(&mut rom, 0x50, 0x80).unwrap();
    rom[0x55] = 0x80;
    rom[0x200..0x205].copy_from_slice(b"\xff\xb8BIT");
    rom[0x209..0x20b].copy_from_slice(&[6, 1]);
    rom[0x20c..0x20e].copy_from_slice(&[b'p', 2]);
    wr16(&mut rom, 0x20e, 4).unwrap();
    wr16(&mut rom, 0x210, 0x280).unwrap();
    wr32(&mut rom, 0x280, 0x300).unwrap();
    rom[0x301..0x305].copy_from_slice(&[4, 6, 1, 0x85]);
    wr32(&mut rom, 0x306, 0x400).unwrap();
    let desc = [
        60 << 16 | 2 << 8 | 1,
        0,
        0,
        0,
        0x100,
        0,
        0x800,
        0,
        0x200,
        0x600,
        0x800,
        0,
        0x800,
        0,
        0,
    ];
    for (i, value) in desc.into_iter().enumerate() {
        wr32(&mut rom, 0x400 + 4 * i, value).unwrap();
    }
    let dmem = &mut rom[0xc3c..];
    dmem[0x100..0x104].copy_from_slice(&[1, 4, 8, 2]);
    wr32(dmem, 0x104, 4).unwrap();
    wr32(dmem, 0x108, 0x200).unwrap();
    wr32(dmem, 0x10c, 0x99).unwrap();
    wr32(dmem, 0x110, 0x300).unwrap();
    wr32(dmem, 0x208, 0x7c0).unwrap();
    rom
}

fn firmware_fixture() -> Vec<u8> {
    let mut elf = vec![0; 64];
    elf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    elf.resize(64 + IMAGE_LEN, 0xa5);
    elf[64 + IMAGE_LEN - 1] = 0x7e;
    let items = [
        (1, 1, 64, IMAGE_LEN),
        (10, 1, elf.len(), 11),
        (21, 1, elf.len() + 11, 64),
        (40, 3, elf.len() + 11 + 64, 50),
    ];
    elf.extend_from_slice(b"580.178.04\0");
    elf.extend_from_slice(&[0x31; 64]);
    elf.extend_from_slice(b"\0.fwimage\0.fwversion\0.fwsignature_tu10x\0.shstrtab\0");
    let shoff = elf.len();
    wr64(&mut elf, 40, shoff as u64).unwrap();
    wr16(&mut elf, 58, 64).unwrap();
    wr16(&mut elf, 60, 5).unwrap();
    wr16(&mut elf, 62, 4).unwrap();
    elf.resize(shoff + 5 * 64, 0);
    for (i, (name, kind, offset, size)) in items.into_iter().enumerate() {
        let at = shoff + (i + 1) * 64;
        wr32(&mut elf, at, name).unwrap();
        wr32(&mut elf, at + 4, kind).unwrap();
        wr64(&mut elf, at + 24, offset as u64).unwrap();
        wr64(&mut elf, at + 32, size as u64).unwrap();
    }
    elf
}

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Memory(bool),
    Master(bool),
    Flush,
    Frts,
    BooterLoad,
    Rpc(u32),
    Sequencer,
    Sb,
    BooterUnload,
    ClearFlush,
    DisplayPut(u32),
}

struct Allocation {
    bytes: Vec<u8>,
    quarantined: bool,
    scatter: bool,
    boot_owned: bool,
}

const DISPLAY_INSTANCE_WINDOW: u32 = 0x1700;
const DISPLAY_FB_FLUSH: u32 = 0x7_0000;
const DISPLAY_CORE_STATUS: u32 = 0x610630;
const DISPLAY_CORE_IDLE: u32 = 0x000b_0000;
const DISPLAY_CORE_WAIT_UPDATE: u32 = 0xa00c_0007;
const DISPLAY_SCAN_EVENT: u32 = 0x611800;
const DISPLAY_LAST_DATA: u32 = 2;
const DISPLAY_WRAP_PUT: u32 = RING_PUT_LIMIT - 4;
const HOST_PHYSICAL_DELTA: u64 = 0x40_0000;
const MOCK_BAR1_ROOT: u64 = FB_BYTES - (16 << 20);
const MOCK_BAR1_INSTANCE: u64 = 0x1_774c_0000;
const MOCK_BAR1_BLOCK: u32 = 0xb8_0f40;
const MOCK_VF_BIND_STATUS: u32 = 0xb8_0f50;
const MOCK_VF_MMU_PDB: u32 = 0xb8_30a0;
const MOCK_VF_MMU_UPPER_PDB: u32 = 0xb8_30a4;
const MOCK_VF_MMU_INVALIDATE: u32 = 0xb8_30b0;

#[derive(Default)]
struct DisplayMock {
    allocs: Vec<(u32, u32, u32)>,
    instance: u64,
    rings: [u64; 2],
    connect_retry: bool,
    scan_started: bool,
    stall_core: bool,
    stall_scan: bool,
    disconnected: bool,
    dp: bool,
    firmware_link: bool,
    boot_console_size: Option<(u32, u32)>,
    boot_console_info: Option<BootConsole>,
    stall_window_latch: bool,
    stall_deallocation: bool,
    corrupt_instance_write: bool,
    fail_bar1_check: bool,
    recover_after_bind: bool,
    rebinds: usize,
    corrupt_bar1_leaf: bool,
    pci_bar1_changed: bool,
    bind_samples: std::collections::VecDeque<u32>,
}

impl DisplayMock {
    fn alloc(&mut self, packet: &[u8]) {
        let (header, params) = RmAllocHeader::decode(packet).unwrap();
        assert_eq!(header.client, DISPLAY_CLIENT);
        assert_eq!(header.status, 0);
        self.allocs
            .push((header.class, header.parent, header.object));
        match header.class {
            0 => {
                assert_eq!((header.parent, header.object), (0, DISPLAY_CLIENT));
                assert_eq!(params.len(), 120);
                assert_eq!(rd32(params, 0).unwrap(), DISPLAY_CLIENT);
                assert_eq!(rd32(params, 4).unwrap(), u32::MAX);
                assert_eq!(&params[8..18], b"NVDDisplay");
            }
            0x0080 => assert_eq!(params, &[0; 56]),
            0x2080 => assert_eq!(params, &[0; 4]),
            0x0073 | 0xc570 | 0xc371 => assert!(params.is_empty()),
            0xc57d | 0xc57e => assert_eq!(params.len(), 40),
            0xc57a => assert_eq!(params, &[0; 16]),
            _ => panic!("unexpected display class {:#x}", header.class),
        }
    }

    fn control(&mut self, packet: &mut [u8]) -> u32 {
        let (header, _) = RmControlHeader::decode(packet).unwrap();
        let params = &mut packet[RM_CONTROL_HEADER_BYTES..];
        let handles = (header.client, header.object);
        match header.cmd {
            0x2080_0a49 | 0x2080_0a58 => assert_eq!(handles, (0x101, 0x103)),
            _ => {
                let class = if header.cmd == 0x5070_0457 {
                    0xc570
                } else {
                    0x0073
                };
                let object = self.allocs.iter().find(|entry| entry.0 == class).unwrap().2;
                assert_eq!(handles, (DISPLAY_CLIENT, object));
            }
        }
        match header.cmd {
            0x2080_0a49 => {
                self.instance = rd64(params, 0).unwrap();
                assert_eq!(self.instance & 0xffff, 0);
                assert_eq!(rd64(params, 8).unwrap(), 0x1_0000);
                assert_eq!(rd32(params, 16).unwrap(), 2);
                assert_eq!(rd32(params, 20).unwrap(), 1);
            }
            0x2080_0a58 => match rd32(params, 0x1c).unwrap() {
                class @ (0xc57d | 0xc57e) => {
                    assert_eq!(rd32(params, 0x28).unwrap(), 3);
                    assert_eq!(rd64(params, 0x10).unwrap(), GSP_PAGE - 1);
                    self.rings[(class - 0xc57d) as usize] = rd64(params, 8).unwrap();
                }
                0xc57a => assert_eq!(params[0x24], 0),
                class => panic!("unexpected pushbuffer class {class:#x}"),
            },
            0x0073_0102 => wr32(params, 8, 4).unwrap(),
            0x0073_0107 => wr32(params, 4, 0x10).unwrap(),
            0x0073_0108 => {
                assert_eq!(rd32(params, 8).unwrap(), 0x10);
                if !self.connect_retry {
                    self.connect_retry = true;
                    wr32(params, 12, 23).unwrap();
                    return 0x55;
                }
                wr32(params, 8, if self.disconnected { 0 } else { 0x10 }).unwrap();
            }
            0x0073_010c => {
                assert_eq!(rd32(params, 4).unwrap(), 0);
                wr32(params, 12, 0x10).unwrap();
            }
            0x0073_02ad => {
                assert_eq!(params.len(), 36);
                params[4] = 1;
            }
            0x0073_0240 => wr32(params, 8, 2).unwrap(),
            0x0073_0250 => {
                wr32(params, 0x10, 1).unwrap();
                wr32(params, 0x18, if self.dp { 0x46 } else { 0x61 }).unwrap();
            }
            0x0073_0245 => {
                assert_eq!(params.len(), 2064);
                wr32(params, 8, 128).unwrap();
                let edid = &mut params[0x10..0x90];
                edid[..8].copy_from_slice(&[0, 255, 255, 255, 255, 255, 255, 0]);
                edid[18..20].copy_from_slice(&[1, 4]);
                edid[54..72].copy_from_slice(&[
                    0x02, 0x3a, 0x80, 0x18, 0x71, 0x38, 0x2d, 0x40, 0x58, 0x2c, 0x45, 0, 0x15,
                    0x2c, 0x21, 0, 0, 0x1e,
                ]);
                edid[127] = 0u8.wrapping_sub(edid.iter().copied().fold(0, u8::wrapping_add));
            }
            0x0073_1152 => {
                wr32(params, 0x28, 0x10).unwrap();
                wr32(params, 0x2c, 1).unwrap();
            }
            0x0073_028b => {
                wr32(params, 0x0c, 2).unwrap(); // SOR.
                wr32(params, 0x10, if self.dp { 9 } else { 1 }).unwrap();
            }
            0x0073_1369 => wr32(params, 8, 4).unwrap(),
            0x0073_1341 => {
                let data: &[u8] = match rd32(params, 0x10).unwrap() {
                    0 => &[0x14, 0x14, 0x84],
                    0x600 if self.firmware_link => &[1],
                    0x100 if self.firmware_link => &[0x14, 0x81],
                    0x202 if self.firmware_link => &[7, 0, 1],
                    addr => panic!("unexpected DPCD address {addr:#x}"),
                };
                params[0x14..0x14 + data.len()].copy_from_slice(data);
                wr32(params, 0x24, data.len() as u32).unwrap();
            }
            0x0073_1360 => {
                if self.firmware_link {
                    wr32(params, 8, 1).unwrap();
                    wr32(params, 12, 0x14).unwrap();
                }
            }
            0x0073_1343 => {
                assert_eq!(rd32(params, 8).unwrap(), 0x83);
                assert_eq!(rd32(params, 12).unwrap(), 0x40604);
            }
            0x5070_0457 => assert!(self.dp),
            0x0073_0273 => assert_eq!(params[8], 1),
            0x0073_0295 => assert_eq!(rd32(params, 8).unwrap(), 1),
            cmd => panic!("unexpected display control {cmd:#x}"),
        }
        0
    }
}

struct Machine {
    rom: Vec<u8>,
    rom_shadow: u32,
    registers: BTreeMap<u32, u32>,
    bar0_window: u32,
    vram_base: u64,
    vram: Vec<u32>,
    vram_sparse: BTreeMap<u64, u32>,
    bar1_mapped: bool,
    bar1_window_offset: u64,
    bar1_active_root: Option<u64>,
    tlb_invalidations: Vec<(u64, u32)>,
    command: u16,
    mapped: bool,
    now_ns: u64,
    mmio_writes: usize,
    config_writes: usize,
    next_iova: u64,
    dma: BTreeMap<u64, Allocation>,
    events: Vec<Event>,
    dmem: Vec<u8>,
    queue_iova: Option<u64>,
    fail_unload: bool,
    fail_unload_rpc: bool,
    stall_commands: bool,
    display: Option<DisplayMock>,
}

impl Machine {
    fn new(command: u16) -> Self {
        let registers = BTreeMap::from([
            (0, 0x1660_00a1),
            (0xa00, 0x166a_1000),
            (PMC_ENABLE, PDISP),
            (0x10_0ce0, (48 << 4) | 7),
            (0x2174c, 1),
            (GSP + 0x108, 32),
        ]);
        Self {
            rom: vbios_fixture(),
            rom_shadow: 1,
            registers,
            bar0_window: 0,
            vram_base: 0,
            vram: Vec::new(),
            vram_sparse: BTreeMap::new(),
            bar1_mapped: false,
            bar1_window_offset: 0,
            bar1_active_root: None,
            tlb_invalidations: Vec::new(),
            command,
            mapped: false,
            now_ns: 0,
            mmio_writes: 0,
            config_writes: 0,
            next_iova: 0x12_0000_0000,
            dma: BTreeMap::new(),
            events: Vec::new(),
            dmem: Vec::new(),
            queue_iova: None,
            fail_unload: false,
            fail_unload_rpc: false,
            stall_commands: false,
            display: None,
        }
    }

    fn vram_word(&self, addr: u64) -> u32 {
        if !self.vram.is_empty() && addr >= self.vram_base {
            let index = ((addr - self.vram_base) >> 2) as usize;
            if let Some(&word) = self.vram.get(index) {
                return word;
            }
        }
        self.vram_sparse.get(&addr).copied().unwrap_or(0)
    }

    fn vram_read64(&self, addr: u64) -> u64 {
        u64::from(self.vram_word(addr)) | (u64::from(self.vram_word(addr + 4)) << 32)
    }

    fn write_vram_word(&mut self, addr: u64, value: u32) {
        const WINDOW: u64 = 32 << 20;
        let instance = self.display.as_ref().map_or(0, |display| display.instance);
        if instance != 0 && addr < instance && addr >= instance.saturating_sub(WINDOW) {
            if self.vram.is_empty() {
                self.vram_base = instance.saturating_sub(WINDOW);
                self.vram.resize((WINDOW >> 2) as usize, 0);
                let end = self.vram_base + WINDOW;
                let moved: Vec<(u64, u32)> = self
                    .vram_sparse
                    .range(self.vram_base..end)
                    .map(|(&k, &v)| (k, v))
                    .collect();
                for (k, v) in moved {
                    self.vram_sparse.remove(&k);
                    self.vram[((k - self.vram_base) >> 2) as usize] = v;
                }
            }
            let index = ((addr - self.vram_base) >> 2) as usize;
            if let Some(slot) = self.vram.get_mut(index) {
                *slot = value;
                return;
            }
        }
        if value == 0 {
            self.vram_sparse.remove(&addr);
        } else {
            self.vram_sparse.insert(addr, value);
        }
    }

    fn write_vram_u64(&mut self, addr: u64, value: u64) {
        self.write_vram_word(addr, value as u32);
        self.write_vram_word(addr + 4, (value >> 32) as u32);
    }

    /// Walks Turing MMU v2 page tables from the last invalidated BAR1 root:
    /// PD3[0] -> PD2[0] -> PD1[va >> 29] -> PD0[(va >> 21) & 0xff] (2 MiB PTE).
    fn translate_bar1(&self, va: u64) -> Option<u64> {
        let root = self.bar1_active_root?;
        let pd2_pde = self.vram_read64(root);
        if pd2_pde & 0x7 != 0x2 {
            return None;
        }
        let pd2 = (pd2_pde & !0xff) << 4;
        let pd1_pde = self.vram_read64(pd2);
        if pd1_pde & 0x7 != 0x2 {
            return None;
        }
        let pd1 = (pd1_pde & !0xff) << 4;
        let pd0_pde = self.vram_read64(pd1 + ((va >> 29) & 0x1ff) * 8);
        if pd0_pde & 0x7 != 0x2 {
            return None;
        }
        let pd0 = (pd0_pde & !0xff) << 4;
        let pte = self.vram_read64(pd0 + ((va >> 21) & 0xff) * 16);
        if pte & 1 == 0 || (pte >> 1) & 3 != 0 {
            return None;
        }
        let phys_2m = (pte & !0xff) << 4;
        Some(phys_2m + (va & 0x1f_ffff))
    }

    fn register(&self, offset: u32) -> u32 {
        self.registers.get(&offset).copied().unwrap_or(0)
    }

    fn mailbox(&self, base: u32) -> u64 {
        u64::from(self.register(base + 0x40)) | (u64::from(self.register(base + 0x44)) << 32)
    }

    fn allocate(&mut self, bytes: u64, scatter: bool) -> u64 {
        let iova = self.next_iova;
        self.next_iova += if scatter { bytes * 2 } else { bytes } + GSP_PAGE;
        self.dma.insert(
            iova,
            Allocation {
                bytes: vec![0; bytes as usize],
                quarantined: false,
                scatter,
                boot_owned: false,
            },
        );
        iova
    }

    fn device_bytes(&self, address: u64, bytes: usize) -> &[u8] {
        let (base, allocation) = self.dma.range(..=address).next_back().unwrap();
        let mut offset = address - base;
        if allocation.scatter {
            assert!(offset % (2 * GSP_PAGE) < GSP_PAGE);
            offset -= offset / (2 * GSP_PAGE) * GSP_PAGE;
        }
        &allocation.bytes[offset as usize..offset as usize + bytes]
    }

    fn device_read64(&self, address: u64) -> u64 {
        rd64(self.device_bytes(address, 8), 0).unwrap()
    }

    fn fwsec(&mut self) {
        assert_eq!(self.command & PCI_MASTER, PCI_MASTER);
        let data = self.device_bytes(rd64(&self.dmem, 0x40).unwrap(), 0x800);
        match rd32(data, 0x200 + 44).unwrap() {
            wire::FWSEC_CMD_FRTS => {
                let frts = rd32(data, 0x7c0 + 32).unwrap();
                self.events.push(Event::Frts);
                assert_eq!(u64::from(frts) << 12, FB_BYTES - (2 << 20));
                self.registers.insert(WPR_LO, frts << 4);
                self.registers.insert(WPR_HI, (frts + 0xff) << 4);
            }
            wire::FWSEC_CMD_SB => self.events.push(Event::Sb),
            cmd => panic!("unexpected FWSEC command {cmd:#x}"),
        }
    }

    fn booter(&mut self) {
        assert_eq!(self.command & PCI_MASTER, PCI_MASTER);
        assert_ne!(self.register(WPR_HI), 0);
        let meta_iova = self.mailbox(SEC2);
        if meta_iova == 0x0000_00ff_0000_00ff {
            self.events.push(Event::BooterUnload);
            if self.fail_unload {
                self.registers.insert(SEC2 + 0x40, 0x88);
                return;
            }
            self.registers.insert(WPR_LO, 0);
            self.registers.insert(WPR_HI, 0);
            self.registers.insert(SEC2 + 0x40, 0);
            self.queue_iova = None;
            return;
        }

        self.events.push(Event::BooterLoad);
        let meta = self.device_bytes(meta_iova, 256);
        assert_eq!(rd64(meta, 0).unwrap(), GSP_FW_WPR_META_MAGIC);
        assert_eq!(rd64(meta, 0x18).unwrap(), IMAGE_LEN as u64);
        assert!(rd64(meta, 0x58).unwrap() >= 16 << 20);
        let root = rd64(meta, 0x10).unwrap();
        let middle = self.device_read64(root);
        let leaf = self.device_read64(middle);
        let first = self.device_read64(leaf);
        assert_eq!(self.device_bytes(first, 1), &[0xa5]);
        assert_eq!(self.device_read64(leaf + 8) - first, 2 * GSP_PAGE);
        let last = self.device_read64(self.device_read64(middle + 8));
        assert_eq!(self.device_bytes(last + 16, 1), &[0x7e]);

        let libos = self.mailbox(GSP);
        let args = self.device_bytes(libos, 3 * wire::LIBOS_ARG_BYTES);
        assert_eq!(rd64(args, 0).unwrap(), wire::libos_id8(b"LOGINIT"));
        let rmargs = rd64(args, 2 * wire::LIBOS_ARG_BYTES + 8).unwrap();
        self.queue_iova = Some(self.device_read64(rmargs));
        self.registers.insert(SEC2 + 0x40, 0);
        self.registers.insert(GSP + 0x1240, 1);
        self.consume_commands();

        // A real sequencer frame with one REG_WRITE attempting to reset PDISP.
        let mut sequencer = [0; 0x34];
        wr32(&mut sequencer, 0, 4).unwrap();
        wr32(&mut sequencer, 4, 3).unwrap();
        wr32(&mut sequencer, 0x2c, PMC_ENABLE).unwrap();
        self.reply(function::EVENT_RUN_CPU_SEQUENCER, 0, 0, &sequencer);
        self.reply(function::EVENT_GSP_INIT_DONE, 0, 0, &[]);
    }

    fn consume_commands(&mut self) {
        if self.stall_commands {
            return;
        }
        let Some(iova) = self.queue_iova else { return };
        let q = Queues::new(QUEUE_BYTES);
        loop {
            let bytes = &mut self.dma.get_mut(&iova).unwrap().bytes;
            let write = rd32(bytes, q.cmdq_write_ptr() as usize).unwrap();
            let read = rd32(bytes, q.cmdq_read_ptr() as usize).unwrap();
            if read == write {
                return;
            }
            let offset = q.cmdq_entry(read) as usize;
            let request = wire::parse_reply_abi(&bytes[offset..offset + FR_HEADER], R580).unwrap();
            let start = offset + FR_HEADER;
            let payload_len = request.payload_len();
            let first = payload_len.min((q.count - read) as usize * GSP_PAGE as usize - FR_HEADER);
            let mut tx = bytes[start..start + first].to_vec();
            if first < payload_len {
                let wrap = q.cmdq_entry(0) as usize;
                tx.extend_from_slice(&bytes[wrap..wrap + (payload_len - first)]);
            }
            let mut result = 0;
            let payload = match request.function {
                function::GSP_SET_SYSTEM_INFO => {
                    assert_eq!(rd32(&tx, 0x58).unwrap(), 0x1f08_10de);
                    assert_eq!(tx[0x380], 1);
                    Vec::new()
                }
                function::SET_REGISTRY => {
                    assert_eq!(rd32(&tx, 0).unwrap() as usize, tx.len());
                    Vec::new()
                }
                function::GET_GSP_STATIC_INFO => {
                    assert_eq!(tx.len(), wire::static_info::BYTES);
                    let mut reply = vec![0; wire::static_info::BYTES];
                    wr64(&mut reply, wire::static_info::FB_LENGTH, FB_BYTES).unwrap();
                    wr64(&mut reply, wire::static_info::BAR1_PDE, MOCK_BAR1_ROOT).unwrap();
                    wr32(&mut reply, wire::static_info::INTERNAL_CLIENT, 0x101).unwrap();
                    wr32(&mut reply, wire::static_info::INTERNAL_SUBDEVICE, 0x103).unwrap();
                    let fb = wire::static_info::FB_REGIONS;
                    wr32(&mut reply, fb, 1).unwrap();
                    wr64(&mut reply, fb + 16, FB_BYTES - 1).unwrap();
                    reply
                }
                function::GSP_RM_ALLOC => {
                    self.display.as_mut().unwrap().alloc(&tx);
                    match rd32(&tx, 0x0c).unwrap() {
                        0xc57d => {
                            self.registers
                                .insert(DISPLAY_CORE_STATUS, DISPLAY_CORE_IDLE);
                        }
                        0xc57e => {
                            self.registers.insert(0x610664, 0x0004_0100);
                        }
                        _ => {}
                    }
                    tx
                }
                function::FREE => {
                    assert!(self.display.is_some());
                    assert_eq!(
                        (
                            rd32(&tx, 0).unwrap(),
                            rd32(&tx, 4).unwrap(),
                            rd32(&tx, 8).unwrap()
                        ),
                        (DISPLAY_CLIENT, 0, DISPLAY_CLIENT)
                    );
                    let display = self.display.as_mut().unwrap();
                    display.allocs.clear();
                    display.scan_started = false;
                    if !display.stall_deallocation {
                        self.registers.insert(DISPLAY_CORE_STATUS, 0);
                        self.registers.insert(0x610664, 0);
                        self.registers.insert(CORE_BAR0, 0);
                        self.registers.insert(CORE_BAR0 + 4, 0);
                        self.registers.insert(WINDOW0_BAR0, DISPLAY_WRAP_PUT);
                        self.registers.insert(WINDOW0_BAR0 + 4, DISPLAY_WRAP_PUT);
                    }
                    tx
                }
                function::GSP_RM_CONTROL
                    if rd32(&tx, 8).unwrap() != uapi::CMD_PMGR_PWR_MONITOR_GET_STATUS =>
                {
                    result = self.display.as_mut().unwrap().control(&mut tx);
                    tx
                }
                function::GSP_RM_CONTROL => {
                    let (header, params) = RmControlHeader::decode(&tx).unwrap();
                    assert_eq!(
                        (header.client, header.object, header.status),
                        (0x101, 0x103, 0)
                    );
                    assert_eq!(header.cmd, uapi::CMD_PMGR_PWR_MONITOR_GET_STATUS);
                    assert_eq!(params.len(), uapi::power_ctrl::PWR_MONITOR_STATUS_SIZE);
                    assert!(params.iter().all(|&byte| byte == 0));
                    wr32(
                        &mut tx,
                        RM_CONTROL_HEADER_BYTES + uapi::power_ctrl::PWR_MONITOR_TOTAL_GPU_MW_OFF,
                        18_500,
                    )
                    .unwrap();
                    tx
                }
                function::UNLOADING_GUEST_DRIVER => {
                    assert_eq!(tx, &[0; 8]);
                    self.registers.insert(GSP + 0x40, 0x8000_0000);
                    if self.fail_unload_rpc {
                        result = 0x40;
                    }
                    Vec::new()
                }
                function => panic!("unexpected RPC {function:#x}"),
            };
            let pages = (FR_HEADER + payload_len).div_ceil(GSP_PAGE as usize) as u32;
            wr32(bytes, q.cmdq_read_ptr() as usize, (read + pages) % q.count).unwrap();
            self.events.push(Event::Rpc(request.function));
            self.reply(request.function, request.sequence, result, &payload);
        }
    }

    fn reply(&mut self, function: u32, sequence: u32, status: u32, payload: &[u8]) {
        let q = Queues::new(QUEUE_BYTES);
        let bytes = &mut self.dma.get_mut(&self.queue_iova.unwrap()).unwrap().bytes;
        let write = rd32(bytes, q.msgq_write_ptr() as usize).unwrap();
        let offset = q.msgq_entry(write) as usize;
        let frame_len = (FR_HEADER + payload.len()).next_multiple_of(GSP_PAGE as usize);
        let mut frame = vec![0; frame_len];
        wire::frame_element_abi(&mut frame, function, payload, sequence, sequence, R580).unwrap();
        wr32(&mut frame, wire::ELEMENT_HEADER_BYTES + 16, status).unwrap();
        let first = frame
            .len()
            .min((q.count - write) as usize * GSP_PAGE as usize);
        bytes[offset..offset + first].copy_from_slice(&frame[..first]);
        if first < frame.len() {
            let start = q.msgq_entry(0) as usize;
            bytes[start..start + frame.len() - first].copy_from_slice(&frame[first..]);
        }
        let pages = frame.len().div_ceil(GSP_PAGE as usize) as u32;
        wr32(
            bytes,
            q.msgq_write_ptr() as usize,
            (write + pages) % q.count,
        )
        .unwrap();
    }
}

type Shared = Rc<RefCell<Machine>>;
struct MockIo(Shared);
struct MockDma(Shared);
struct MockScatter(Shared, u64);

impl RegisterIo for MockIo {
    fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
        let hw = self.0.borrow();
        assert!(hw.mapped);
        if offset == MOCK_VF_BIND_STATUS {
            assert!(!hw.tlb_invalidations.is_empty());
            drop(hw);
            let mut hw = self.0.borrow_mut();
            if let Some(sample) = hw.display.as_mut().unwrap().bind_samples.pop_front() {
                hw.registers.insert(offset, sample);
            }
            return Ok(hw.register(offset));
        }
        if (PROM..PROM + 0x10_0000).contains(&offset) {
            assert_eq!(hw.rom_shadow & 1, 0);
            return Ok(rd32(&hw.rom, (offset - PROM) as usize).unwrap_or(u32::MAX));
        }
        if offset == 0x616330
            && hw
                .display
                .as_ref()
                .is_some_and(|display| display.firmware_link)
        {
            let frame = (hw.now_ns / 16_666_667) as u16;
            return Ok(u32::from(frame) << 16);
        }
        if (0x70_0000..0x80_0000).contains(&offset) {
            let addr = (u64::from(hw.bar0_window) << 16) + u64::from(offset - 0x70_0000);
            let is_instance = hw.display.as_ref().is_some_and(|display| {
                if display.instance != 0 {
                    (display.instance..display.instance + 0x1_0000).contains(&addr)
                } else {
                    // During initialize_instance before WRITE_INSTANCE_MEMORY,
                    // instance sits at the top of the client heap.
                    addr >= FB_BYTES - (300 << 20) && addr < MOCK_BAR1_ROOT && offset >= 0x70_fffc
                }
            });
            if !is_instance {
                return Ok(hw.vram_word(addr));
            }
        }
        Ok(hw.register(offset))
    }

    fn write32(&mut self, offset: u32, value: u32) -> Result<(), NvStatus> {
        let mut hw = self.0.borrow_mut();
        assert!(hw.mapped);
        hw.mmio_writes += 1;
        if offset == MOCK_BAR1_BLOCK {
            assert_eq!(value, hw.register(MOCK_BAR1_BLOCK));
            assert_eq!(value, 0x8017_74c0);
            let display = hw.display.as_mut().unwrap();
            assert!(display.fail_bar1_check);
            display.rebinds += 1;
            if display.recover_after_bind {
                display.fail_bar1_check = false;
                display.bind_samples = [1, 2, 0].into();
            }
        }
        if offset == DISPLAY_INSTANCE_WINDOW {
            hw.bar0_window = value;
            hw.registers.insert(offset, value);
            return Ok(());
        }
        if (0x70_0000..0x80_0000).contains(&offset) {
            let addr = (u64::from(hw.bar0_window) << 16) + u64::from(offset - 0x70_0000);
            let is_instance = hw.display.as_ref().is_some_and(|display| {
                if display.instance != 0 {
                    (display.instance..display.instance + 0x1_0000).contains(&addr)
                } else {
                    addr >= FB_BYTES - (300 << 20) && addr < MOCK_BAR1_ROOT && offset >= 0x70_fffc
                }
            });
            if !is_instance {
                hw.write_vram_word(addr, value);
                return Ok(());
            }
        }
        hw.registers.insert(offset, value);
        if offset == 0x70_2040
            && hw
                .display
                .as_ref()
                .is_some_and(|display| display.corrupt_instance_write)
        {
            hw.registers.insert(offset, value ^ 1);
        }
        if offset == SYSMEM_FLUSH {
            assert_eq!(hw.command & PCI_MASTER, 0);
            let event = if value == 0 {
                Event::ClearFlush
            } else {
                let iova = u64::from(value) << 8;
                assert_eq!(hw.device_bytes(iova, 1), &[0]);
                Event::Flush
            };
            hw.events.push(event);
        } else if offset == GSP + 0x1c0 {
            hw.dmem.clear();
        } else if offset == GSP + 0x1c4 {
            hw.dmem.extend_from_slice(&value.to_le_bytes());
        } else if offset == GSP + 0x100 && value == 2 {
            hw.fwsec();
            hw.registers.insert(GSP + 0x100, 0x10);
        } else if offset == SEC2 + 0x100 && value == 2 {
            hw.booter();
            hw.registers.insert(SEC2 + 0x100, 0x10);
        } else if offset == DOORBELL {
            hw.consume_commands();
        } else if offset == PMC_ENABLE {
            hw.events.push(Event::Sequencer);
        } else if offset == DISPLAY_FB_FLUSH {
            assert_eq!(value, 1);
            hw.registers.insert(offset, 0);
        } else if offset == MOCK_VF_MMU_INVALIDATE {
            let pdb_lo = hw.register(MOCK_VF_MMU_PDB);
            let pdb_hi = hw.register(MOCK_VF_MMU_UPPER_PDB);
            assert_eq!(pdb_lo & 2, 0); // VID_MEM aperture.
            let pdb = (u64::from(pdb_lo >> 4) << 12) | (u64::from(pdb_hi & 0xf_ffff) << 40);
            hw.tlb_invalidations.push((pdb, value));
            if value == 0x8000_00c5 {
                hw.bar1_active_root = Some(pdb);
                if hw.tlb_invalidations.len() == 1
                    && hw.display.as_ref().is_some_and(|d| d.corrupt_bar1_leaf)
                {
                    let pd2 = (hw.vram_read64(pdb) & !0xff) << 4;
                    let pd1 = (hw.vram_read64(pd2) & !0xff) << 4;
                    let pd0 = (hw.vram_read64(pd1) & !0xff) << 4;
                    hw.write_vram_u64(pd0 + 8 * 16, 0); // 16 MiB scratch leaf
                }
            }
            hw.registers.insert(offset, value & !(1 << 31));
        } else if offset == DISPLAY_SCAN_EVENT {
            assert_eq!(value, DISPLAY_LAST_DATA);
            hw.registers.insert(offset, 0);
        } else if matches!(offset, CORE_BAR0 | WINDOW0_BAR0) {
            let index = usize::from(offset == WINDOW0_BAR0);
            let ring = hw.display.as_ref().unwrap().rings[index];
            let packet = hw.device_bytes(ring, value as usize);
            assert_eq!(rd32(packet, packet.len() - 8).unwrap(), 0x40200);
            let expected_update = u32::from(offset == WINDOW0_BAR0);
            assert_eq!(rd32(packet, packet.len() - 4).unwrap(), expected_update);
            if offset == WINDOW0_BAR0 {
                // Core and Window are kicked before either completion is
                // awaited, matching the C5 reference commit sequence.
                assert!(
                    hw.register(DISPLAY_CORE_STATUS) == DISPLAY_CORE_IDLE
                        || hw.register(DISPLAY_CORE_STATUS) == DISPLAY_CORE_WAIT_UPDATE
                );
                let jump = hw.device_bytes(ring + u64::from(DISPLAY_WRAP_PUT), 4);
                assert_eq!(rd32(jump, 0).unwrap(), RING_JUMP_TO_START);
                let methods = packet
                    .chunks_exact(8)
                    .map(|pair| (rd32(pair, 0).unwrap() & 0x3fff, rd32(pair, 4).unwrap()))
                    .collect::<Vec<_>>();
                for (method, data) in methods {
                    hw.registers.insert(WINDOW0_BAR0 + method, data);
                }
                // UPDATE validates ASSEMBLY. The physical trace had valid
                // ARMED geometry while these ASSEMBLY fields were zero.
                let size = 1080 << 16 | 1920;
                assert_eq!(hw.register(WINDOW0_BAR0 + 0x224), size);
                assert_eq!(hw.register(WINDOW0_BAR0 + 0x228), 0x10);
                assert!(matches!(hw.register(WINDOW0_BAR0 + 0x22c), 0xcf | 0xe6));
                assert!(hw.register(WINDOW0_BAR0 + 0x230) >= 120);
                assert_eq!(hw.register(WINDOW0_BAR0 + 0x298), size);
                assert_eq!(hw.register(WINDOW0_BAR0 + 0x2a4), size);
                assert_eq!(hw.register(WINDOW0_BAR0 + 0x2a8), 0x11);
                assert_eq!(hw.register(WINDOW0_BAR0 + 0x2ec), 0x0001_0000);
                assert_eq!(hw.register(WINDOW0_BAR0 + 0x308), 0);
                assert_eq!(hw.register(WINDOW0_BAR0 + 0x370), 0);
                assert_eq!(hw.register(WINDOW0_BAR0 + 0x374), 0);
                assert_eq!(hw.register(WINDOW0_BAR0 + 0x400), 0x0001_0000);
                assert_eq!(hw.register(WINDOW0_BAR0 + 0x414), 0x0001_0000);
                assert_eq!(hw.register(WINDOW0_BAR0 + 0x428), 0x0001_0000);
                let context = hw.register(WINDOW0_BAR0 + 0x240);
                if !hw.display.as_ref().unwrap().stall_window_latch {
                    hw.registers.insert(0x690a40, context);
                }
                hw.display.as_mut().unwrap().scan_started = true;
            } else if hw.display.as_ref().unwrap().firmware_link {
                assert_eq!(packet.len(), 32);
                assert_eq!(rd32(packet, 0).unwrap(), 0x41000);
                assert_eq!(rd32(packet, 16).unwrap(), 0x41010);
                hw.registers
                    .insert(DISPLAY_CORE_STATUS, DISPLAY_CORE_WAIT_UPDATE);
            } else {
                // TU106 trace requires EXT_PACKET_WIN=NONE; the C5 usage
                // bounds remain independent of the active width.
                assert!(matches!(
                    rd32(packet, 0x00).unwrap(),
                    0x40300 | 0x40320 | 0x40340 | 0x40360
                ));
                assert!(matches!(
                    rd32(packet, 0x04).unwrap(),
                    0x101 | 0x201 | 0x501 | 0x801 | 0x901
                ));
                assert_eq!(rd32(packet, 0x08).unwrap(), 0x41000);
                assert_eq!(rd32(packet, 0x0c).unwrap(), 0);
                assert_eq!(rd32(packet, 0x10).unwrap(), 0x41004);
                assert_eq!(rd32(packet, 0x14).unwrap(), 0x0001_ffff);
                assert_eq!(rd32(packet, 0x18).unwrap(), 0x41010);
                assert_eq!(rd32(packet, 0x1c).unwrap() & !0x7fff, 0x0010_0000);
                assert!(rd32(packet, 0x1c).unwrap() & 0x7fff > 0);
                assert!(packet.chunks_exact(8).any(|pair| {
                    let method = rd32(pair, 0).unwrap() & 0x3ff;
                    let value = rd32(pair, 4).unwrap();
                    method == 0x04 && value & 0xff & !0x0c == 0x41 && value & !0xff == 0xfc00_0000
                }));
                assert!(packet.chunks_exact(8).any(|pair| {
                    rd32(pair, 0).unwrap() & 0x3ff == 0x30 && rd32(pair, 4).unwrap() == 0x1004
                }));
                // TU106 trace: GET reached PUT while Core waited for UPDATE.
                hw.registers
                    .insert(DISPLAY_CORE_STATUS, DISPLAY_CORE_WAIT_UPDATE);
            }
            hw.registers.insert(offset + 4, value);
            hw.events.push(Event::DisplayPut(offset));
        }
        Ok(())
    }
}

impl Clock for MockIo {
    fn now_ns(&self) -> u64 {
        self.0.borrow().now_ns
    }
    fn busy_us(&mut self, us: u32) {
        self.0.borrow_mut().now_ns += u64::from(us) * 1_000;
    }
    fn sleep_ms(&mut self, ms: u32) {
        let mut hw = self.0.borrow_mut();
        hw.now_ns += u64::from(ms) * 1_000_000;
        if hw.register(DISPLAY_CORE_STATUS) == DISPLAY_CORE_WAIT_UPDATE
            && hw
                .display
                .as_ref()
                .is_some_and(|display| !display.stall_core)
        {
            hw.registers.insert(DISPLAY_CORE_STATUS, DISPLAY_CORE_IDLE);
        }
        if hw
            .display
            .as_ref()
            .is_some_and(|display| display.scan_started && !display.stall_scan)
        {
            hw.registers.insert(DISPLAY_SCAN_EVENT, DISPLAY_LAST_DATA);
        }
    }
}

impl PciIo for MockIo {
    fn config_read16(&mut self, offset: u32) -> u16 {
        match offset {
            0 => 0x10de,
            2 => 0x1f08,
            PCI_COMMAND => self.0.borrow().command,
            0x2c => 0x10de,
            0x2e => 0,
            _ => panic!("unexpected PCI config offset {offset:#x}"),
        }
    }

    fn config_read32(&mut self, offset: u32) -> u32 {
        match offset {
            0x08 => 0x0300_00a1,
            0x10 => 0x8000_0000,
            0x14 => 0xc,
            0x18 => {
                let hw = self.0.borrow();
                if hw.display.as_ref().is_some_and(|d| d.pci_bar1_changed) {
                    2
                } else {
                    1
                }
            }
            0x50 => self.0.borrow().rom_shadow,
            _ => panic!("unexpected PCI config offset {offset:#x}"),
        }
    }

    fn config_write32(&mut self, offset: u32, value: u32) {
        assert_eq!(offset, 0x50);
        let mut hw = self.0.borrow_mut();
        hw.config_writes += 1;
        hw.rom_shadow = value;
    }

    fn memory_enable(&mut self, enable: bool) -> Result<(), NvStatus> {
        let mut hw = self.0.borrow_mut();
        hw.command = (hw.command & !PCI_MEMORY) | (u16::from(enable) * PCI_MEMORY);
        hw.config_writes += 1;
        hw.events.push(Event::Memory(enable));
        Ok(())
    }

    fn bus_master(&mut self, enable: bool) -> Result<(), NvStatus> {
        let mut hw = self.0.borrow_mut();
        hw.command = (hw.command & !PCI_MASTER) | (u16::from(enable) * PCI_MASTER);
        hw.config_writes += 1;
        hw.events.push(Event::Master(enable));
        Ok(())
    }

    fn info(&mut self) -> PciInfo {
        PciInfo {
            bar0: 0x8000_0000,
            bar1: 0x1_0000_0000,
            bar0_size: 16 << 20,
            bar1_size: 256 << 20,
            bdf: 1 << 8,
            page_size: 4096,
            ..PciInfo::default()
        }
    }

    fn boot_console_size(&mut self) -> Option<(u32, u32)> {
        self.0.borrow().display.as_ref()?.boot_console_size
    }

    fn boot_console_info(&mut self) -> Option<BootConsole> {
        self.0.borrow().display.as_ref()?.boot_console_info
    }

    fn map_bar0(&mut self) -> Result<(), NvStatus> {
        let mut hw = self.0.borrow_mut();
        assert_ne!(hw.command & PCI_MEMORY, 0);
        hw.mapped = true;
        Ok(())
    }

    fn map_bar1(&mut self) -> Result<(), NvStatus> {
        let mut hw = self.0.borrow_mut();
        assert_ne!(hw.command & PCI_MEMORY, 0);
        hw.bar1_mapped = true;
        hw.bar1_window_offset = 0;
        Ok(())
    }

    fn map_bar1_range(&mut self, offset: u64, bytes: u64) -> Result<(), NvStatus> {
        assert_eq!(bytes, 0x1000);
        let mut hw = self.0.borrow_mut();
        assert_ne!(hw.command & PCI_MEMORY, 0);
        hw.bar1_mapped = true;
        assert_eq!(hw.register(MOCK_VF_BIND_STATUS) & 3, 0);
        hw.bar1_window_offset = offset;
        Ok(())
    }

    fn unmap_bar1(&mut self) {
        self.0.borrow_mut().bar1_mapped = false;
    }

    fn bar1_read32(&mut self, offset: u64) -> Result<u32, NvStatus> {
        let hw = self.0.borrow();
        assert!(hw.bar1_mapped);
        if hw
            .display
            .as_ref()
            .is_some_and(|display| display.fail_bar1_check)
        {
            // TU106 early-firmware trace, 22:46:13. Each retry invalidates once.
            return Ok([0xbad0_acd7, 0xbad0_ac2c, 0xbad0_ac36][hw.tlb_invalidations.len() - 1]);
        }
        Ok(hw
            .translate_bar1(hw.bar1_window_offset + offset)
            .map_or(u32::MAX, |phys| hw.vram_word(phys)))
    }

    fn bar1_write32(&mut self, offset: u64, value: u32) -> Result<(), NvStatus> {
        let mut hw = self.0.borrow_mut();
        assert!(hw.bar1_mapped);
        assert!(!hw.display.as_ref().is_some_and(|d| d.fail_bar1_check));
        if let Some(phys) = hw.translate_bar1(hw.bar1_window_offset + offset) {
            hw.write_vram_word(phys, value);
        }
        Ok(())
    }
}

impl Backend for MockDma {
    fn allocate(&mut self, bytes: u64, alignment: u64) -> Result<Backing, BackendError> {
        let token = self.0.borrow_mut().allocate(bytes, false);
        self.0.borrow_mut().dma.get_mut(&token).unwrap().boot_owned = true;
        Ok(Backing {
            token,
            cpu_token: token | 1 << 63,
            bytes,
            alignment,
            coherent: true,
        })
    }

    fn map(&mut self, backing: &Backing) -> Result<DeviceMapping, BackendError> {
        Ok(DeviceMapping {
            token: backing.token,
            address: backing.token,
            bytes: backing.bytes,
        })
    }

    fn sync_for_device(
        &mut self,
        _: &Backing,
        _: &DeviceMapping,
        _: u64,
        _: u64,
    ) -> Result<(), BackendError> {
        Ok(())
    }

    fn sync_for_cpu(
        &mut self,
        _: &Backing,
        _: &DeviceMapping,
        _: u64,
        _: u64,
    ) -> Result<(), BackendError> {
        Ok(())
    }

    fn unmap(&mut self, _: &Backing, _: &DeviceMapping) -> Result<(), BackendError> {
        Ok(())
    }

    fn release(&mut self, backing: &Backing) -> Result<(), BackendError> {
        assert!(
            !self
                .0
                .borrow_mut()
                .dma
                .remove(&backing.token)
                .unwrap()
                .quarantined
        );
        Ok(())
    }
}

impl CpuAccessBackend for MockDma {
    fn read_cpu(
        &mut self,
        access: CpuAccess<'_>,
        offset: u64,
        out: &mut [u8],
    ) -> Result<(), BackendError> {
        self.read_shared(access.backing(), offset, out)
            .map_err(|_| BackendError(-1))
    }

    fn write_cpu(
        &mut self,
        access: CpuAccess<'_>,
        offset: u64,
        data: &[u8],
    ) -> Result<(), BackendError> {
        self.write_shared(access.backing(), offset, data)
            .map_err(|_| BackendError(-1))
    }
}

impl SystemMemoryBackend for MockDma {
    fn flush_system_memory(&mut self, _: CpuAccess<'_>) -> Result<(), BackendError> {
        Ok(())
    }
}

impl BootDma for MockDma {
    type Scatter = MockScatter;

    fn allocate_scatter(&self, bytes: u64) -> Result<MockScatter, NvStatus> {
        Ok(MockScatter(
            self.0.clone(),
            self.0.borrow_mut().allocate(bytes, true),
        ))
    }

    fn allocate_contiguous(&self, bytes: u64) -> Result<MockScatter, NvStatus> {
        Ok(MockScatter(
            self.0.clone(),
            self.0.borrow_mut().allocate(bytes, false),
        ))
    }

    fn read_shared(&self, backing: &Backing, offset: u64, out: &mut [u8]) -> Result<(), NvStatus> {
        out.copy_from_slice(
            self.0
                .borrow()
                .device_bytes(backing.token + offset, out.len()),
        );
        Ok(())
    }

    fn write_shared(&self, backing: &Backing, offset: u64, source: &[u8]) -> Result<(), NvStatus> {
        let mut hw = self.0.borrow_mut();
        let offset = offset as usize;
        hw.dma.get_mut(&backing.token).unwrap().bytes[offset..offset + source.len()]
            .copy_from_slice(source);
        Ok(())
    }

    fn load_word(&self, backing: &Backing, offset: u64) -> Result<u32, NvStatus> {
        Ok(rd32(self.0.borrow().device_bytes(backing.token + offset, 4), 0).unwrap())
    }

    fn store_word(&self, backing: &Backing, offset: u64, value: u32) -> Result<(), NvStatus> {
        self.write_shared(backing, offset, &value.to_le_bytes())
    }

    fn fence(&self) {}

    fn quarantine(&self) {
        for allocation in self
            .0
            .borrow_mut()
            .dma
            .values_mut()
            .filter(|v| v.boot_owned)
        {
            allocation.quarantined = true;
        }
    }
}

impl ScatterMemory for MockScatter {
    fn write(&self, offset: u64, source: &[u8]) -> Result<(), NvStatus> {
        let mut hw = self.0.borrow_mut();
        let offset = offset as usize;
        hw.dma.get_mut(&self.1).unwrap().bytes[offset..offset + source.len()]
            .copy_from_slice(source);
        Ok(())
    }

    fn segment(&self, offset: u64) -> Result<PageRun, NvStatus> {
        let hw = self.0.borrow();
        let allocation = &hw.dma[&self.1];
        if allocation.scatter {
            Ok(PageRun::new(self.1 + 2 * offset, GSP_PAGE))
        } else {
            Ok(PageRun::new(
                self.1 + offset,
                allocation.bytes.len() as u64 - offset,
            ))
        }
    }

    fn quarantine(&self) {
        self.0
            .borrow_mut()
            .dma
            .get_mut(&self.1)
            .unwrap()
            .quarantined = true;
    }
}

impl DisplayDma for MockDma {
    type Buffer = MockScatter;

    fn allocate_display(&self, bytes: u64, alignment: u64) -> Result<MockScatter, NvStatus> {
        assert_eq!(alignment, GSP_PAGE);
        self.allocate_contiguous(bytes)
    }
}

impl DisplayBuffer for MockScatter {
    fn address(&self) -> u64 {
        self.1
    }

    fn physical_address(&self) -> Result<u64, NvStatus> {
        Ok(self.1 + HOST_PHYSICAL_DELTA)
    }
}

impl Drop for MockScatter {
    fn drop(&mut self) {
        let mut hw = self.0.borrow_mut();
        if !hw.dma[&self.1].quarantined {
            hw.dma.remove(&self.1);
        }
    }
}

fn mock(command: u16) -> (MockIo, MockDma, Shared) {
    let hw = Rc::new(RefCell::new(Machine::new(command)));
    (MockIo(hw.clone()), MockDma(hw.clone()), hw)
}

fn mock_display(stall_scan: bool) -> (crate::gsp_boot::Session<MockIo, MockDma>, Shared) {
    let (io, dma, shared) = mock(PCI_MEMORY);
    {
        let mut hw = shared.borrow_mut();
        hw.display = Some(DisplayMock {
            stall_scan,
            ..Default::default()
        });
        hw.registers.insert(MOCK_BAR1_BLOCK, 0x8017_74c0);
        hw.write_vram_u64(MOCK_BAR1_INSTANCE + 0x200, MOCK_BAR1_ROOT | 0xc00);
        hw.write_vram_u64(MOCK_BAR1_INSTANCE + 0x208, (256 << 20) - 1);
        hw.bar0_window = 0x22;
        hw.registers.insert(DISPLAY_INSTANCE_WINDOW, 0x22);
        hw.registers.insert(DISPLAY_CORE_STATUS, DISPLAY_CORE_IDLE);
        // Live TU106 Window(0) reports SUBDEVICE_ACTIVE (29) and READ_PENDING
        // (26) alongside STATE=IDLE (4) and UPD_STATE=IDLE (1).
        hw.registers.insert(0x610664, 0x2404_0100);
        hw.registers.insert(WINDOW0_BAR0, DISPLAY_WRAP_PUT);
        hw.registers.insert(WINDOW0_BAR0 + 4, DISPLAY_WRAP_PUT);
        hw.registers.insert(DISPLAY_SCAN_EVENT, DISPLAY_LAST_DATA); // Stale timing event.
    }
    let outcome = bring_up(io, dma, 9, true, &firmware_fixture()).unwrap();
    (outcome.session.unwrap(), shared)
}

#[test]
fn stage2_bridge_presents_coherent_scanout_and_frees_its_rm_client() {
    let (mut gsp, shared) = mock_display(false);
    let mut display = DisplaySession::new();
    let boot_time = shared.borrow().now_ns;
    display.start(&mut gsp).unwrap();
    let info = display.info().unwrap();
    assert_eq!((info.width, info.height, info.stride), (1920, 1080, 7680));
    assert_eq!(
        (info.refresh_millihz, info.edid_bytes, info.display_id),
        (60_000, 128, 0x10)
    );
    let surface = display.active().unwrap().buffers[0];
    assert_eq!(info.base_addr, surface.range.base);
    {
        let hw = shared.borrow();
        let rm = hw.display.as_ref().unwrap();
        let handle = |class| rm.allocs.iter().find(|entry| entry.0 == class).unwrap().2;
        assert_eq!(
            rm.allocs
                .iter()
                .map(|&(class, parent, _)| (class, parent))
                .collect::<Vec<_>>(),
            [
                (0, 0),
                (0x0080, DISPLAY_CLIENT),
                (0x2080, handle(0x0080)),
                (0x0073, handle(0x0080)),
                (0xc570, handle(0x0080)),
                (0xc371, handle(0x2080)),
                (0xc57d, handle(0xc570)),
                (0xc57e, handle(0xc570)),
                (0xc57a, handle(0xc570)),
            ]
        );
        assert!(rm.instance >= gsp.static_info.heap_base);
        assert!(rm.instance + 0xffff <= gsp.static_info.heap_limit);
        assert!(surface.range.base >= gsp.static_info.heap_base);
        assert!(surface.range.base + surface.range.bytes <= rm.instance);
        assert_eq!(hw.register(DISPLAY_INSTANCE_WINDOW), 0x22);
        assert_eq!(hw.register(0x70_2040), 5); // Scanout is VIDMEM (PHYSICAL_NVM) with write access.
        assert_eq!(hw.register(0x70_2044), (surface.range.base >> 8) as u32);
        assert_eq!(
            hw.vram_word(surface.range.base).to_le_bytes(),
            [192, 192, 192, 255]
        );
        assert_eq!(
            hw.vram_word(surface.range.base + 240 * 4).to_le_bytes(),
            [0, 192, 192, 255]
        );
        assert_eq!(
            hw.vram_word(surface.range.base + u64::from(info.stride))
                .to_le_bytes(),
            [192, 192, 192, 255]
        );
        assert!(hw.now_ns >= boot_time + 24_000_000); // RM retry delay plus a new scan event.
        assert!(hw.events.ends_with(&[
            Event::DisplayPut(CORE_BAR0),
            Event::DisplayPut(WINDOW0_BAR0)
        ]));
    }
    let ring = shared.borrow().display.as_ref().unwrap().rings[1];
    display.close(&mut gsp).unwrap();
    assert!(display.info().is_none());
    assert!(shared.borrow().dma.contains_key(&ring));
    gsp.stop().unwrap();
    drop(display);
    let hw = shared.borrow();
    assert!(hw.events.contains(&Event::Rpc(function::FREE)));
    assert!(hw.dma.is_empty());
}

#[test]
fn stage2_dp_hotplug_retries_after_first_frame_timeout_and_releases_old_buffers() {
    use crate::display::Hotplug;

    let (mut gsp, shared) = mock_display(true);
    shared.borrow_mut().display.as_mut().unwrap().dp = true;
    let mut display = DisplaySession::new();
    assert!(matches!(
        display.start(&mut gsp),
        Err(StartError::Rm(DisplayError::Submit {
            channel: Channel::Window(0),
            ..
        }))
    ));
    for _ in 0..2 {
        let old_ring = shared.borrow().display.as_ref().unwrap().rings[1];
        shared.borrow_mut().display.as_mut().unwrap().disconnected = true;
        assert!(matches!(display.poll_hotplug(&mut gsp), Hotplug::Unchanged));
        assert!(matches!(
            display.poll_hotplug(&mut gsp),
            Hotplug::Disconnected
        ));
        assert!(display.info().is_none());
        assert!(shared.borrow().dma.contains_key(&old_ring));

        let mut hw = shared.borrow_mut();
        let rm = hw.display.as_mut().unwrap();
        rm.disconnected = false;
        rm.stall_scan = false;
        drop(hw);
        assert!(matches!(display.poll_hotplug(&mut gsp), Hotplug::Unchanged));
        assert!(matches!(display.poll_hotplug(&mut gsp), Hotplug::Ready));
        assert_eq!(display.info().unwrap().height, 1080);
        assert!(!shared.borrow().dma.contains_key(&old_ring));
    }
    let hw = shared.borrow();
    assert_eq!(
        hw.events
            .iter()
            .filter(|event| **event == Event::Rpc(function::FREE))
            .count(),
        2
    );
    let ring0 = hw.display.as_ref().unwrap().rings[0];
    let ring1 = hw.display.as_ref().unwrap().rings[1];
    assert!(hw.dma.contains_key(&ring0));
    assert!(hw.dma.contains_key(&ring1));
}

#[test]
fn stage2_waits_for_stable_connect_when_no_display_was_present_at_startup() {
    use crate::display::Hotplug;

    let (mut gsp, shared) = mock_display(false);
    shared.borrow_mut().display.as_mut().unwrap().disconnected = true;
    let mut display = DisplaySession::new();
    assert!(matches!(
        display.start(&mut gsp),
        Err(StartError::Rm(DisplayError::NoConnectedOutput))
    ));
    shared.borrow_mut().display.as_mut().unwrap().disconnected = false;
    assert!(matches!(display.poll_hotplug(&mut gsp), Hotplug::Unchanged));
    shared.borrow_mut().display.as_mut().unwrap().disconnected = true;
    assert!(matches!(display.poll_hotplug(&mut gsp), Hotplug::Unchanged));
    assert!(display.info().is_none());
    assert!(!shared.borrow().events.contains(&Event::Rpc(function::FREE)));

    shared.borrow_mut().display.as_mut().unwrap().disconnected = false;
    assert!(matches!(display.poll_hotplug(&mut gsp), Hotplug::Unchanged));
    assert!(matches!(display.poll_hotplug(&mut gsp), Hotplug::Ready));
    assert_eq!(display.info().unwrap().display_id, 0x10);
}

#[test]
fn stage2_hotplug_stops_submitting_when_the_gsp_queue_stalls() {
    use crate::display::Hotplug;

    let (mut gsp, shared) = mock_display(false);
    let mut display = DisplaySession::new();
    display.start(&mut gsp).unwrap();
    let scanout = display.info().unwrap();
    shared.borrow_mut().stall_commands = true;
    assert!(
        matches!(display.poll_hotplug(&mut gsp), Hotplug::ProbeFailed(
        DisplayError::Control { error: DisplayBackendError(status), .. }
    ) if status == NvStatus::TIMEOUT.0)
    );
    let writes = shared.borrow().mmio_writes;
    for _ in 0..64 {
        assert!(matches!(display.poll_hotplug(&mut gsp), Hotplug::Stopped));
    }
    assert_eq!(shared.borrow().mmio_writes, writes);
    assert_eq!(display.info(), Some(scanout));
    shared.borrow_mut().stall_commands = false;
    let mut power = [0; uapi::power_ctrl::PWR_MONITOR_STATUS_SIZE];
    gsp.control(uapi::CMD_PMGR_PWR_MONITOR_GET_STATUS, &mut power)
        .unwrap();
}

#[test]
fn stage2_hotplug_preserves_dma_when_the_previous_channels_do_not_deallocate() {
    use crate::display::Hotplug;

    let (mut gsp, shared) = mock_display(false);
    let mut display = DisplaySession::new();
    display.start(&mut gsp).unwrap();
    let ring = shared.borrow().display.as_ref().unwrap().rings[1];
    let mut hw = shared.borrow_mut();
    let rm = hw.display.as_mut().unwrap();
    rm.disconnected = true;
    rm.stall_deallocation = true;
    drop(hw);
    assert!(matches!(display.poll_hotplug(&mut gsp), Hotplug::Unchanged));
    assert!(matches!(
        display.poll_hotplug(&mut gsp),
        Hotplug::Disconnected
    ));
    shared.borrow_mut().display.as_mut().unwrap().disconnected = false;
    assert!(matches!(display.poll_hotplug(&mut gsp), Hotplug::Unchanged));
    assert!(matches!(
        display.poll_hotplug(&mut gsp),
        Hotplug::Failed(StartError::Quiesce(NvStatus::TIMEOUT))
    ));
    assert!(matches!(display.poll_hotplug(&mut gsp), Hotplug::Stopped));
    assert!(display.info().is_none());
    assert!(shared.borrow().dma.contains_key(&ring));
    let mut power = [0; uapi::power_ctrl::PWR_MONITOR_STATUS_SIZE];
    gsp.control(uapi::CMD_PMGR_PWR_MONITOR_GET_STATUS, &mut power)
        .unwrap();
}

#[test]
fn stage2_reads_the_running_dp_raster_before_binding_the_window() {
    for (raster_register, boot_console_size) in [
        (1080 << 16 | 1920, None),
        (0, Some((1920, 1080))),
        (0xbadf_1000, Some((1920, 1080))),
    ] {
        let (mut gsp, shared) = mock_display(false);
        {
            let mut hw = shared.borrow_mut();
            let display = hw.display.as_mut().unwrap();
            display.dp = true;
            display.firmware_link = true;
            display.boot_console_size = boot_console_size;
            hw.registers.insert(0x616340, raster_register);
            hw.registers.insert(0x616314, 0x8000);
        }
        let mut display = DisplaySession::new();
        display.start(&mut gsp).unwrap();
        assert_eq!(display.info().unwrap().refresh_millihz, 60_000);
        assert_eq!(shared.borrow().register(CORE_BAR0), 0x20);
    }
}

#[test]
fn stage2_initializes_window_assembly_from_armed_boot_layout() {
    for (storage, pitch, format, stall_window_latch) in [
        (0x10, 0x80, 0xcf, false),
        (0x10, 0x78, 0xe6, false),
        (0x10, 0x78, 0xcf, true),
        (0, 0x78, 0xcf, false),
        (0x10, 0x77, 0xcf, false),
    ] {
        let (mut gsp, shared) = mock_display(false);
        {
            let mut hw = shared.borrow_mut();
            let display = hw.display.as_mut().unwrap();
            display.dp = true;
            display.firmware_link = true;
            display.boot_console_size = Some((1920, 1080));
            display.stall_window_latch = stall_window_latch;
            hw.registers.insert(0x616314, 0x8000);
            hw.registers.insert(0x688300, 0x901); // Armed DP-B SOR on head 0.
            hw.registers.insert(0x689000, 0); // Armed Window 0 owner is head 0.
            hw.registers.insert(0x690a24, 1080 << 16 | 1920);
            hw.registers.insert(0x690a28, storage);
            hw.registers.insert(0x690a2c, format);
            hw.registers.insert(0x690a30, pitch);
            hw.registers.insert(0x690a40, 0x100); // Firmware context.
            hw.registers.insert(WINDOW0_BAR0 + 0x22c, 0xe9);
            // The remaining ASSEMBLY geometry starts at zero, as measured.
        }
        let mut display = DisplaySession::new();
        let result = display.start(&mut gsp);
        let compatible = storage == 0x10 && pitch >= 0x78;
        if !compatible {
            assert!(matches!(
                result,
                Err(StartError::Rm(DisplayError::Submit {
                    channel: Channel::Window(0),
                    error: SubmitError::BeforePut(DisplayBackendError(status)),
                })) if status == NvStatus::INVALID_STATE.0
            ));
            assert!(display.info().is_none());
        } else if stall_window_latch {
            assert!(matches!(
                result,
                Err(StartError::Rm(DisplayError::Submit {
                    channel: Channel::Window(0),
                    error: SubmitError::CompletionUnknown(DisplayBackendError(status)),
                })) if status == NvStatus::INVALID_STATE.0
            ));
            assert!(display.info().is_none());
        } else {
            result.unwrap();
            assert_eq!(display.info().unwrap().stride, pitch << 6);
        }
        let hw = shared.borrow();
        assert!(!hw.events.contains(&Event::DisplayPut(CORE_BAR0)));
        assert_eq!(
            hw.events.contains(&Event::DisplayPut(WINDOW0_BAR0)),
            compatible
        );
        if compatible {
            assert_eq!(hw.register(WINDOW0_BAR0 + 0x230), pitch);
            assert_eq!(hw.register(WINDOW0_BAR0 + 0x22c), format);
        }
    }
}

#[test]
fn stage2_bar1_identity_maps_vram_and_adopts_live_boot_desktop() {
    for bar1_offset in [0u64, 0x20_0000] {
        let (mut gsp, shared) = mock_display(false);
        let sentinel_first = 0xaabb_ccdd;
        let sentinel_last = 0x1122_3344;
        let last_row = bar1_offset + 8192 * 1079;
        {
            let mut hw = shared.borrow_mut();
            let display = hw.display.as_mut().unwrap();
            display.dp = true;
            display.firmware_link = true;
            display.boot_console_size = Some((1920, 1080));
            display.boot_console_info = Some(BootConsole {
                bar1_offset,
                width: 1920,
                height: 1080,
                row_bytes: 8192,
            });
            hw.write_vram_word(bar1_offset, sentinel_first);
            hw.write_vram_word(last_row, sentinel_last);
            hw.registers.insert(0x616314, 0x8000);
            hw.registers.insert(0x688300, 0x901);
            hw.registers.insert(0x689000, 0);
            hw.registers.insert(0x690a24, 1080 << 16 | 1920);
            hw.registers.insert(0x690a28, 0x10);
            hw.registers.insert(0x690a2c, 0xcf);
            hw.registers.insert(0x690a30, 0x80);
            hw.registers.insert(0x690a40, 0x100);
            hw.registers.insert(WINDOW0_BAR0 + 0x22c, 0xe9);
        }
        let mut display = DisplaySession::new();
        display.start(&mut gsp).unwrap();

        let active = display.active().unwrap();
        assert_eq!(active.front_buffer, 0);
        assert!(display.desktop_scanout_ready());
        assert!(!gsp.metal_memory_ready()); // This fixture did not reserve GPU heaps.
        assert_eq!(active.buffers[0].range.base, bar1_offset);
        assert_ne!(active.buffers[1].range.base, bar1_offset);
        assert_eq!(
            display.info().unwrap().base_addr,
            0x1_0000_0000 + bar1_offset
        );

        let hw = shared.borrow();
        // Live desktop pixels in the adopted boot framebuffer must stay intact.
        assert_eq!(hw.vram_word(bar1_offset), sentinel_first);
        assert_eq!(hw.vram_word(last_row), sentinel_last);
        // BAR1 MMU v2 page tables map BAR1 [0..256 MiB) 1:1 to VRAM.
        assert!(!hw.bar1_mapped);
        assert_eq!(hw.tlb_invalidations, [(MOCK_BAR1_ROOT, 0x8000_00c5)]);
        assert_eq!(hw.translate_bar1(bar1_offset), Some(bar1_offset));
        assert_eq!(hw.translate_bar1(last_row), Some(last_row));
        assert_eq!(hw.translate_bar1((256 << 20) - 4), Some((256 << 20) - 4));
        assert_eq!(hw.translate_bar1(256 << 20), None);
        // Probe words outside the boot console were restored to zero.
        assert_eq!(hw.vram_word((16 << 20) + 0x1000), 0);
        assert_eq!(hw.vram_word((16 << 20) + 0x1004), 0);
        let text = core::str::from_utf8(display.diagnostics()).unwrap();
        assert!(text.contains("Stage 2 BAR1 identity mapped"));
        assert!(text.contains("Stage 2 live desktop scanout"));

        let modes = display.available_modes();
        assert!(!modes.is_empty());
        assert_eq!(modes[0].width, 1920);
        assert_eq!(modes[0].height, 1080);
        assert_eq!(modes[0].stride, 8192);
        // Same-mode set_mode is a clean no-op; unsupported mode returns ModeUnavailable.
        drop(hw);
        display.set_mode(&mut gsp, 1920, 1080, 60_000).unwrap();
        assert!(matches!(
            display.set_mode(&mut gsp, 3840, 2160, 60_000),
            Err(StartError::Rm(DisplayError::ModeUnavailable))
        ));
    }
}

#[test]
fn stage2_bar1_waits_for_pending_and_outstanding_but_ignores_bar2() {
    let (mut gsp, shared) = mock_display(false);
    shared.borrow_mut().display.as_mut().unwrap().bind_samples = [1, 2, 0xc].into();
    let mut display = DisplaySession::new();
    display.start(&mut gsp).unwrap();
    let hw = shared.borrow();
    assert_eq!(hw.register(MOCK_VF_BIND_STATUS), 0xc);
    assert_eq!(hw.display.as_ref().unwrap().rebinds, 0);
    assert_eq!(hw.tlb_invalidations, [(MOCK_BAR1_ROOT, 0x8000_00c5)]);
    let text = core::str::from_utf8(display.diagnostics()).unwrap();
    assert!(text.contains("BAR1 bind first=Some(1) last=Some(c) result=Ok(())"));
    assert!(text.contains("check=0x6a102b1a/0x51de0ba1"));
}

#[test]
fn stage2_bar1_bind_failure_rolls_back_without_mapping_or_publishing() {
    for (status, expected) in [
        (1, NvStatus::TIMEOUT),
        (2, NvStatus::TIMEOUT),
        (0xbad0_acd7, NvStatus::INVALID_STATE),
        (u32::MAX, NvStatus::GPU_IS_LOST),
    ] {
        let (mut gsp, shared) = mock_display(false);
        let original = 0x1234_5678_9abc_def0;
        {
            let mut hw = shared.borrow_mut();
            hw.write_vram_u64(MOCK_BAR1_ROOT, original);
            hw.registers.insert(MOCK_VF_BIND_STATUS, status);
        }
        let mut display = DisplaySession::new();
        assert!(matches!(display.start(&mut gsp), Err(StartError::Bar1(s)) if s == expected));
        let hw = shared.borrow();
        assert_eq!(hw.bar1_window_offset, 0);
        assert_eq!(hw.vram_read64(MOCK_BAR1_ROOT), original);
        assert_eq!(hw.tlb_invalidations, [(MOCK_BAR1_ROOT, 0x8000_00c5); 2]);
        assert_eq!(gsp.gpu_bar1_mapped, 0);
        assert!(hw.display.as_ref().unwrap().allocs.is_empty());
        assert!(!display.desktop_scanout_ready());
    }
}

#[test]
fn stage2_bar1_rebind_recovers_only_after_rechecking_the_marker() {
    let (mut gsp, shared) = mock_display(false);
    {
        let mut hw = shared.borrow_mut();
        // Stale TU106 snapshot from the uncached boot. No W1C writes.
        hw.registers.insert(0xb8_3090, 0x100702);
        hw.registers.insert(0xb8_3080, 0x1d7000);
        let mock = hw.display.as_mut().unwrap();
        mock.fail_bar1_check = true;
        mock.recover_after_bind = true;
    }
    let mut display = DisplaySession::new();
    display.start(&mut gsp).unwrap();
    let hw = shared.borrow();
    assert_eq!(hw.display.as_ref().unwrap().rebinds, 1);
    assert_eq!(hw.tlb_invalidations, [(MOCK_BAR1_ROOT, 0x8000_00c5); 2]);
    assert!(!hw.bar1_mapped);
    assert!(!hw.registers.contains_key(&0xb8_3094));
    let text = core::str::from_utf8(display.diagnostics()).unwrap();
    assert!(text.contains("marker=0x6a102b1a"));
    assert!(text.contains("instance=0x1774c0000"));
    assert!(text.contains("BAR1 walk"));
    assert!(text.contains("BAR1 rebind block=0x801774c0 result=Ok(())"));
    assert!(text.contains("check=0x6a102b1a/0x51de0ba1"));
}

#[test]
fn stage2_bar1_rejects_unsafe_rebind_and_restores_root() {
    for scenario in ["pci", "block", "pdb", "limit", "leaf", "busy", "fault"] {
        let (mut gsp, shared) = mock_display(false);
        let original = 0x1234_5678_9abc_def0;
        {
            let mut hw = shared.borrow_mut();
            hw.write_vram_u64(MOCK_BAR1_ROOT, original);
            hw.display.as_mut().unwrap().fail_bar1_check = true;
            match scenario {
                "pci" => hw.display.as_mut().unwrap().pci_bar1_changed = true,
                "block" => {
                    hw.registers.insert(MOCK_BAR1_BLOCK, 0xa017_74c0);
                }
                "pdb" => hw.write_vram_u64(MOCK_BAR1_INSTANCE + 0x200, MOCK_BAR1_ROOT + 0x1c00),
                "limit" => hw.write_vram_u64(MOCK_BAR1_INSTANCE + 0x208, 0xfff),
                "leaf" => hw.display.as_mut().unwrap().corrupt_bar1_leaf = true,
                "busy" => hw.display.as_mut().unwrap().bind_samples = [0, 0, 2].into(),
                "fault" => {
                    hw.registers.insert(0xb8_3094, 1 << 31);
                }
                _ => unreachable!(),
            }
        }
        let mut display = DisplaySession::new();
        assert!(matches!(display.start(&mut gsp), Err(StartError::Bar1(_))));
        let hw = shared.borrow();
        assert_eq!(hw.display.as_ref().unwrap().rebinds, 0, "{scenario}");
        assert_eq!(hw.vram_read64(MOCK_BAR1_ROOT), original);
        assert_eq!(gsp.gpu_bar1_mapped, 0);
        assert!(!hw.bar1_mapped);
        assert!(hw.display.as_ref().unwrap().allocs.is_empty());
    }
}

#[test]
fn stage2_bar1_identity_failure_restores_root_and_stops_before_display_publication() {
    let (mut gsp, shared) = mock_display(false);
    gsp.prepare_gpu_heap().unwrap();
    let original_root_entry = 0x1234_5678_9abc_def0;
    {
        let mut hw = shared.borrow_mut();
        hw.write_vram_u64(MOCK_BAR1_ROOT, original_root_entry);
        let display = hw.display.as_mut().unwrap();
        display.dp = true;
        display.firmware_link = true;
        display.boot_console_size = Some((1920, 1080));
        display.fail_bar1_check = true;
        hw.registers.insert(0x616314, 0x8000);
        hw.registers.insert(0x688300, 0x901);
        hw.registers.insert(0x689000, 0);
        hw.registers.insert(0x690a24, 1080 << 16 | 1920);
        hw.registers.insert(0x690a28, 0x10);
        hw.registers.insert(0x690a2c, 0xcf);
        hw.registers.insert(0x690a30, 0x80);
        hw.registers.insert(0x690a40, 0x100);
        hw.registers.insert(WINDOW0_BAR0 + 0x22c, 0xe9);
    }
    let mut display = DisplaySession::new();
    let before_allocs = shared.borrow().display.as_ref().unwrap().allocs.len();
    assert!(matches!(
        display.start(&mut gsp),
        Err(crate::display::StartError::Bar1(_))
    ));
    assert!(!display.desktop_scanout_ready());
    assert!(!gsp.metal_memory_ready());
    assert!(display.active().is_none());
    assert!(matches!(
        display.poll_hotplug(&mut gsp),
        crate::display::Hotplug::Stopped
    ));
    let hw = shared.borrow();
    assert!(!hw.bar1_mapped);
    assert_eq!(hw.vram_read64(MOCK_BAR1_ROOT), original_root_entry);
    // Install, retry twice, then invalidate again after restoring the old root.
    assert_eq!(hw.tlb_invalidations, [(MOCK_BAR1_ROOT, 0x8000_00c5); 4]);
    let text = core::str::from_utf8(display.diagnostics()).unwrap();
    assert!(text.contains("Stage 2 BAR1 identity failed"));
    for got in ["0xbad0acd7", "0xbad0ac2c", "0xbad0ac36"] {
        assert!(text.contains(&alloc::format!("got={got} reverse skipped")));
    }
    assert_eq!(
        text.matches("BAR1 bind first=Some(0) last=Some(0)").count(),
        4
    );
    assert_eq!(hw.display.as_ref().unwrap().rebinds, 1);
    assert!(text.contains("bind=Ok(0) block=Ok(801774c0) fault=Ok(0) info=Ok(0) addr=Ok(0)/Ok(0)"));
    assert!(!text.contains("Stage 2 live desktop scanout"));
    assert!(!text.contains("before PUT"));
    let mock = hw.display.as_ref().unwrap();
    assert_eq!(
        mock.allocs.len(),
        before_allocs,
        "failed BAR1 validation must not allocate display RM objects"
    );
    assert!(
        mock.rings.iter().all(|address| *address == 0),
        "failed BAR1 validation must not publish a display ring"
    );
    assert!(
        !mock.scan_started,
        "failed BAR1 validation must not start scanout"
    );
}

#[test]
fn stage2_rejects_a_silent_scanout_descriptor_write_failure_before_put() {
    let (mut gsp, shared) = mock_display(false);
    shared
        .borrow_mut()
        .display
        .as_mut()
        .unwrap()
        .corrupt_instance_write = true;
    let mut display = DisplaySession::new();
    assert!(matches!(
        display.start(&mut gsp),
        Err(StartError::Rm(DisplayError::InstMem(
            nv_display::instmem::BindError::Io(DisplayBackendError(status))
        ))) if status == NvStatus::INVALID_STATE.0
    ));
    assert!(display.info().is_none());
    let hw = shared.borrow();
    assert_eq!(hw.register(DISPLAY_INSTANCE_WINDOW), 0x22);
    assert!(!hw.events.contains(&Event::DisplayPut(CORE_BAR0)));
    assert!(!hw.events.contains(&Event::DisplayPut(WINDOW0_BAR0)));
}

#[test]
fn stage2_submits_window_while_first_core_update_is_pending() {
    let (mut gsp, shared) = mock_display(false);
    shared.borrow_mut().display.as_mut().unwrap().stall_core = true;
    let mut display = DisplaySession::new();
    assert!(matches!(
        display.start(&mut gsp),
        Err(StartError::Rm(DisplayError::Submit {
            channel: Channel::Core,
            error: SubmitError::CompletionUnknown(DisplayBackendError(status)),
        })) if status == NvStatus::TIMEOUT.0
    ));
    assert!(display.info().is_none());
    let hw = shared.borrow();
    assert_eq!(hw.register(CORE_BAR0 + 4), hw.register(CORE_BAR0));
    assert_eq!(hw.register(DISPLAY_CORE_STATUS), DISPLAY_CORE_WAIT_UPDATE);
    assert!(hw.events.contains(&Event::DisplayPut(CORE_BAR0)));
    assert!(hw.events.contains(&Event::DisplayPut(WINDOW0_BAR0)));
}

#[test]
fn stage2_window_timeout_leaves_gsp_telemetry_available() {
    let (mut gsp, shared) = mock_display(true);
    let mut display = DisplaySession::new();
    assert!(matches!(
        display.start(&mut gsp),
        Err(StartError::Rm(DisplayError::Submit {
            channel: Channel::Window(0),
            error: SubmitError::CompletionUnknown(DisplayBackendError(status)),
        })) if status == NvStatus::TIMEOUT.0
    ));
    assert!(display.info().is_none());
    let diagnostics = display.diagnostics().to_vec();
    let text = core::str::from_utf8(&diagnostics).unwrap();
    assert!(text.contains("instmem verified"));
    assert!(text.contains("Window(0) before PUT"));
    assert!(text.contains("Window(0) after failure"));
    assert!(text.contains("Stage 2 display failed at Window(0) completion after PUT"));
    let ring = shared.borrow().display.as_ref().unwrap().rings[1];
    assert!(shared.borrow().dma.contains_key(&ring));
    let mut power = [0; uapi::power_ctrl::PWR_MONITOR_STATUS_SIZE];
    gsp.control(uapi::CMD_PMGR_PWR_MONITOR_GET_STATUS, &mut power)
        .unwrap();
    assert_eq!(
        rd32(&power, uapi::power_ctrl::PWR_MONITOR_TOTAL_GPU_MW_OFF).unwrap(),
        18_500
    );
    assert_eq!(display.diagnostics(), diagnostics);
    display.close(&mut gsp).unwrap();
    shared.borrow_mut().fail_unload_rpc = true;
    assert!(gsp.stop().unwrap_err().quarantined);
    display.quarantine();
    drop(display);
    assert!(shared.borrow().dma[&ring].quarantined);
}

#[test]
fn gpu_heap_excludes_an_offset_4k_boot_console() {
    let (mut gsp, shared) = mock_display(false);
    let console = BootConsole {
        bar1_offset: 2 << 20,
        width: 3840,
        height: 2160,
        row_bytes: 16384,
    };
    shared
        .borrow_mut()
        .display
        .as_mut()
        .unwrap()
        .boot_console_info = Some(console);
    let end = console.bar1_offset + u64::from(console.row_bytes) * u64::from(console.height);
    gsp.prepare_gpu_heap().unwrap();
    assert_eq!(
        gsp.static_info.heap_base,
        end + (((256 << 20) - end - 2 * GSP_PAGE) / 2)
    );
}

#[test]
fn gpu_heap_is_reserved_before_display_without_breaking_bar1_identity_probe() {
    let (mut gsp, shared) = mock_display(false);
    assert!(!gsp.metal_memory_ready());
    let initial_base = gsp.static_info.heap_base;
    gsp.prepare_gpu_heap().unwrap();
    assert!(gsp.static_info.heap_base > initial_base);
    let partition = gsp.static_info.heap_base;
    gsp.prepare_gpu_heap().unwrap();
    assert_eq!(gsp.static_info.heap_base, partition);
    assert!(!gsp.metal_memory_ready());
    let mut display = DisplaySession::new();
    assert!(!display.desktop_scanout_ready());
    display.start(&mut gsp).unwrap();
    assert!(gsp.metal_memory_ready());
    let mapped = gsp.gpu_bar1_mapped;
    gsp.gpu_bar1_mapped = partition - 1;
    assert!(!gsp.metal_memory_ready());
    gsp.gpu_bar1_mapped = mapped;
    let text = core::str::from_utf8(display.diagnostics()).unwrap();
    assert!(text.contains("Stage 2 BAR1 identity mapped"));
    let active = display.active().unwrap();
    for buffer in active.buffers {
        assert!(buffer.range.base >= partition);
    }
    drop(shared);
}

#[test]
fn level_zero_is_read_only() {
    for command in [PCI_MEMORY | PCI_MASTER, 0] {
        let (io, dma, hw) = mock(command);
        let result = bring_up(io, dma, 0, true, &[]).unwrap();
        assert!(result.session.is_none());
        let hw = hw.borrow();
        assert_eq!(hw.mapped, command & PCI_MEMORY != 0);
        assert_eq!((hw.mmio_writes, hw.config_writes), (0, 0));
        assert!(hw.events.is_empty());
        assert!(hw.dma.is_empty());
    }
}

#[test]
fn tu106_runs_full_boot_and_clean_teardown() {
    let (io, dma, hw) = mock(PCI_MEMORY | PCI_MASTER);
    let result = bring_up(io, dma, 9, true, &firmware_fixture()).unwrap();
    let info = result.info.unwrap();
    assert_eq!(info.heap_base, 16 << 20);
    assert!(info.heap_limit < FB_BYTES - (2 << 20));

    result.session.unwrap().stop().unwrap();
    let hw = hw.borrow();
    assert_eq!(hw.rom_shadow, 1);
    assert_eq!(hw.register(PMC_ENABLE), PDISP);
    assert_eq!(hw.command, PCI_MEMORY);
    assert_eq!(hw.register(WPR_HI), 0);
    assert_eq!(hw.register(SYSMEM_FLUSH), 0);
    assert!(hw.dma.is_empty());
    assert_eq!(
        hw.events,
        [
            Event::Master(false),
            Event::Flush,
            Event::Master(true),
            Event::Frts,
            Event::BooterLoad,
            Event::Rpc(function::GSP_SET_SYSTEM_INFO),
            Event::Rpc(function::SET_REGISTRY),
            Event::Sequencer,
            Event::Rpc(function::GET_GSP_STATIC_INFO),
            Event::Rpc(function::UNLOADING_GUEST_DRIVER),
            Event::Sb,
            Event::BooterUnload,
            Event::Master(false),
            Event::ClearFlush,
        ]
    );
}

#[test]
fn engine_dma_grows_independently_of_boot_slots_and_is_released() {
    use crate::gpu_rm::Rpc;
    let (mut session, shared) = mock_display(false);
    let boot = shared.borrow().dma.len();
    let buffers: Vec<_> = (0..258)
        .map(|_| session.system_alloc(2 * GSP_PAGE).unwrap())
        .collect();
    assert_eq!(shared.borrow().dma.len(), boot + buffers.len());
    for address in buffers {
        assert!(!shared.borrow().dma[&address].scatter);
        session.system_free(address).unwrap();
        assert!(session.system_free(address).is_err());
    }
    assert_eq!(shared.borrow().dma.len(), boot);
    session.system_alloc(GSP_PAGE).unwrap();
    session.stop().unwrap();
    assert!(shared.borrow().dma.is_empty());
}

#[test]
fn unload_failure_quarantines_coherent_and_scatter_dma() {
    use crate::gpu_rm::Rpc;
    for fail_booter in [true, false] {
        let (io, dma, hw) = mock(PCI_MEMORY);
        let mut session = bring_up(io, dma, 9, true, &firmware_fixture())
            .unwrap()
            .session
            .unwrap();
        let engine = session.system_alloc(GSP_PAGE).unwrap();
        hw.borrow_mut().fail_unload = fail_booter;
        hw.borrow_mut().fail_unload_rpc = !fail_booter;
        let failure = session.stop().unwrap_err();
        assert_eq!(failure.stage, Stage::Unload);
        assert_eq!(
            failure.status,
            NvStatus(if fail_booter { 0x88 } else { 0x40 })
        );
        assert!(failure.quarantined);
        let hw = hw.borrow();
        assert_eq!(hw.command & PCI_MASTER, 0);
        assert_ne!(hw.register(SYSMEM_FLUSH), 0);
        assert!(hw.dma.values().any(|allocation| allocation.scatter));
        assert!(hw.dma.values().any(|allocation| !allocation.scatter));
        assert!(hw.dma[&engine].quarantined);
        assert!(hw.dma.values().all(|allocation| allocation.quarantined));
    }
}

#[test]
fn preexisting_wpr2_stops_before_hardware_writes() {
    let (io, dma, hw) = mock(PCI_MEMORY | PCI_MASTER);
    hw.borrow_mut().registers.insert(WPR_HI, 0x5ff_ffff);
    let Err(failure) = bring_up(io, dma, 9, true, &firmware_fixture()) else {
        panic!("GSP boot proceeded despite active WPR2");
    };
    assert_eq!(failure.status, NvStatus::STATE_IN_USE);
    assert!(failure.cleanup_status.is_none());
    assert!(!failure.quarantined);
    let hw = hw.borrow();
    assert_eq!((hw.mmio_writes, hw.config_writes), (0, 0));
    assert!(hw.dma.is_empty());
}

#[test]
fn diagnostic_level_unloads_and_restores_memory_decode() {
    let (io, dma, hw) = mock(0);
    let result = bring_up(io, dma, 8, true, &firmware_fixture()).unwrap();
    assert!(result.info.is_some());
    assert!(result.session.is_none());
    let hw = hw.borrow();
    assert_eq!(hw.command, 0);
    assert_eq!(hw.events.first(), Some(&Event::Memory(true)));
    assert_eq!(hw.events.last(), Some(&Event::Memory(false)));
    assert!(hw.dma.is_empty());
}

#[derive(Default)]
struct TestMemory {
    maps: Rc<core::cell::Cell<usize>>,
}

struct TestMapping {
    maps: Rc<core::cell::Cell<usize>>,
    _buffer: Rc<[u8]>,
}

impl Drop for TestMapping {
    fn drop(&mut self) {
        self.maps.set(self.maps.get() - 1);
    }
}

impl ClientMemory for TestMemory {
    type Buffer = Rc<[u8]>;
    type Mapping = TestMapping;

    fn allocate(&self, bytes: u64) -> Result<Self::Buffer, uapi::NvStatus> {
        Ok(vec![0; bytes as usize].into())
    }

    fn map(
        &self,
        buffer: &Self::Buffer,
        offset: u64,
        bytes: u64,
    ) -> Result<Self::Mapping, uapi::NvStatus> {
        assert!(offset + bytes <= buffer.len() as u64);
        self.maps.set(self.maps.get() + 1);
        Ok(TestMapping {
            maps: self.maps.clone(),
            _buffer: buffer.clone(),
        })
    }

    fn map_physical(&self, _: u64, bytes: u64) -> Result<Self::Mapping, uapi::NvStatus> {
        self.maps.set(self.maps.get() + 1);
        Ok(TestMapping {
            maps: self.maps.clone(),
            _buffer: vec![0; bytes as usize].into(),
        })
    }

    fn dma_pages(
        &self,
        buffer: &Self::Buffer,
        offset: u64,
        bytes: u64,
    ) -> Result<Vec<u64>, uapi::NvStatus> {
        assert!(offset + bytes <= buffer.len() as u64);
        Ok((0..bytes / 4096)
            .map(|page| 0x20000000 + offset + page * 4096)
            .collect())
    }
}

struct WireFirmware {
    state: crate::gpu_rm::State,
    io: crate::gpu_rm::tests::Io,
}
impl FirmwareControl for WireFirmware {
    fn control(&mut self, _: u32, _: &mut [u8]) -> Result<(), uapi::NvStatus> {
        unreachable!()
    }
    fn gpu_open(&mut self) -> Result<u32, uapi::NvStatus> {
        self.state
            .open(&mut self.io)
            .map_err(|e| uapi::NvStatus(e.0))
    }
    fn gpu_alloc(
        &mut self,
        c: u32,
        p: u32,
        o: u32,
        k: u32,
        args: &mut [u8],
    ) -> Result<(), uapi::NvStatus> {
        self.state
            .allocate(&mut self.io, c, p, o, k, args)
            .map_err(|e| uapi::NvStatus(e.0))
    }
    fn gpu_free(&mut self, c: u32, p: u32, o: u32) -> Result<(), uapi::NvStatus> {
        self.state
            .free(&mut self.io, c, p, o)
            .map_err(|e| uapi::NvStatus(e.0))
    }
    fn gpu_vram_cpu(
        &mut self,
        c: u32,
        o: u32,
        off: u64,
        bytes: u64,
    ) -> Result<u64, uapi::NvStatus> {
        self.state
            .vram_range(c, o, off, bytes)
            .map(|base| 0x100000000 + base)
            .map_err(|e| uapi::NvStatus(e.0))
    }
    fn gpu_map(
        &mut self,
        c: u32,
        s: u32,
        o: u32,
        off: u64,
        va: u64,
        bytes: u64,
        pages: &[u64],
        read_only: bool,
    ) -> Result<u64, uapi::NvStatus> {
        self.state
            .map_with_access(&mut self.io, c, s, o, off, va, bytes, pages, read_only)
            .map_err(|e| uapi::NvStatus(e.0))
    }
    fn gpu_unmap(
        &mut self,
        c: u32,
        s: u32,
        o: u32,
        va: u64,
        bytes: u64,
    ) -> Result<(), uapi::NvStatus> {
        self.state
            .unmap(&mut self.io, c, s, o, va, bytes)
            .map_err(|e| uapi::NvStatus(e.0))
    }
}

fn wire_device() -> (RmHarness, WireFirmware, u32) {
    let mut state = crate::gpu_rm::State::default();
    let mut info = nv_core::gpu::ga10x_gsp::StaticInfo {
        heap_base: 16 << 20,
        heap_limit: (256 << 20) - 1,
        fb_length: 256 << 20,
        ..Default::default()
    };
    state.reserve(&mut info, 64 << 20).unwrap();
    let mut firmware = WireFirmware {
        state,
        io: Default::default(),
    };
    let mut rm = RmHarness::new();
    let (device, _) = rm.hierarchy(0x200);
    let mut params = [0; uapi::NvVaspaceAllocParams::SIZE];
    uapi::NvVaspaceAllocParams {
        va_size: 1 << 40,
        big_page_size: 65536,
        ..Default::default()
    }
    .to_bytes(&mut params)
    .unwrap();
    let request = uapi::RmAlloc {
        h_root: 0x200,
        h_parent: device,
        h_new: 0x203,
        class: uapi::CLASS_VASPACE_FERMI,
        params_size: params.len() as u32,
        ..Default::default()
    };
    assert_eq!(
        rm.call(Sel::RmAlloc, request, &mut params, Some(&mut firmware))
            .0
            .status,
        0
    );
    (rm, firmware, device)
}

#[test]
fn queue_import_checks_ownership_budget_and_gpu_read_only_mapping() {
    use nv_core::mmu::v2_map::{APERTURE_SYSMEM_COHERENT, encode_v2_pte};
    use uapi::NvStatus;
    let (mut rm, mut firmware, device) = wire_device();
    let pin: Rc<[u8]> = vec![0; 8192].into();
    let (other, _) = rm.hierarchy(0x300);
    let mut import =
        |root, dev, h, bytes| rm.client.import_surface(root, dev, h, pin.clone(), bytes);
    assert_eq!(import(0x300, other, 7, 8192), Err(NvStatus::INVALID_STATE));
    assert_eq!(
        import(0x200, other, 7, 8192),
        Err(NvStatus::INVALID_OBJECT_HANDLE)
    );
    for n in [0, 1, 4097, (2048 << 20) + 4096] {
        assert_eq!(import(0x200, device, 7, n), Err(NvStatus::INVALID_LIMIT));
    }
    for h in [0, u32::MAX] {
        assert_eq!(
            import(0x200, device, h, 8192),
            Err(NvStatus::INVALID_OBJECT_HANDLE)
        );
    }
    import(0x200, device, 7, 8192).unwrap();
    assert_eq!(
        import(0x200, device, 7, 8192),
        Err(NvStatus::INSERT_DUPLICATE_NAME)
    );
    assert_eq!(
        import(0x200, device, 8, 2048 << 20),
        Err(NvStatus::INSUFFICIENT_RESOURCES)
    );
    assert_eq!(Rc::strong_count(&pin), 2);
    let cpu = uapi::RmMapMemory {
        h_client: 0x200,
        h_device: device,
        h_memory: 7,
        length: 8192,
        ..Default::default()
    };
    assert_eq!(
        rm.call(Sel::RmMapMemory, cpu, &mut [], Some(&mut firmware))
            .0
            .status,
        NvStatus::NOT_SUPPORTED.0
    );
    assert_eq!(rm.maps.get(), 0);
    let dma = uapi::RmMapMemoryDma {
        h_client: 0x200,
        h_device: device,
        h_dma: 0x203,
        h_memory: 7,
        length: 8192,
        ..Default::default()
    };
    for offset in [0, 4096] {
        let part = uapi::RmMapMemoryDma {
            offset,
            length: 4096,
            ..dma
        };
        assert_eq!(
            rm.call(Sel::RmMapMemoryDma, part, &mut [], Some(&mut firmware))
                .0
                .status,
            NvStatus::INVALID_LIMIT.0
        );
    }
    let (mapped, _) = rm.call(Sel::RmMapMemoryDma, dma, &mut [], Some(&mut firmware));
    assert_eq!(mapped.status, 0);
    for page in [0x20000000, 0x20001000] {
        let pte = encode_v2_pte(page, APERTURE_SYSMEM_COHERENT, 0, true, true);
        assert!(firmware.io.words.values().any(|v| *v == pte as u32));
    }
    assert_eq!(
        rm.call(Sel::RmMapMemoryDma, dma, &mut [], Some(&mut firmware))
            .0
            .status,
        NvStatus::INVALID_STATE.0
    );
    assert_eq!(rm.free(0x200, device, 7), NvStatus::INVALID_STATE.0);
    let unmap = uapi::RmUnmapMemoryDma {
        h_client: 0x200,
        h_device: device,
        h_dma: 0x203,
        h_memory: 7,
        dma_offset: mapped.dma_offset,
        size: 8192,
        ..Default::default()
    };
    assert_eq!(
        rm.call(Sel::RmUnmapMemoryDma, unmap, &mut [], Some(&mut firmware))
            .0
            .status,
        0
    );
    assert_eq!(rm.free(0x200, device, 7), 0);
    assert_eq!(Rc::strong_count(&pin), 1);
    assert!(rm.client.close_gpu(Some(&mut firmware)));
}

#[test]
fn queue_import_retains_failed_publication_until_confirmed_root_free() {
    let (mut rm, mut firmware, device) = wire_device();
    let pin: Rc<[u8]> = vec![0; 4096].into();
    rm.client
        .import_surface(0x200, device, 7, pin.clone(), 4096)
        .unwrap();
    let dma = uapi::RmMapMemoryDma {
        h_client: 0x200,
        h_device: device,
        h_dma: 0x203,
        h_memory: 7,
        length: 4096,
        ..Default::default()
    };
    firmware.io.fail_flush = true;
    assert_ne!(
        rm.call(Sel::RmMapMemoryDma, dma, &mut [], Some(&mut firmware))
            .0
            .status,
        0
    );
    assert_eq!(rm.free(0x200, device, 7), uapi::NvStatus::INVALID_STATE.0);
    firmware.io.fail_flush = false;
    firmware.io.fail_free = true;
    assert!(!rm.client.close_gpu(Some(&mut firmware)));
    assert_eq!(Rc::strong_count(&pin), 2);
    firmware.io.fail_free = false;
    assert!(rm.client.close_gpu(Some(&mut firmware)));
    assert_eq!(Rc::strong_count(&pin), 1);
}

#[test]
fn gpu_wire_memory_path_uses_real_vm_manager_and_rejects_live_backing_free() {
    let (mut rm, mut firmware, device) = wire_device();
    let mut memory = [0; uapi::NvMemoryAllocParams::SIZE];
    uapi::NvMemoryAllocParams {
        owner: 0x200,
        size: 272,
        alignment: 4096,
        attr: uapi::mem_attr::PHYSICALITY_CONTIGUOUS | uapi::mem_attr::COHERENCY_WRITE_COMBINE,
        ..Default::default()
    }
    .to_bytes(&mut memory)
    .unwrap();
    let request = uapi::RmAlloc {
        h_root: 0x200,
        h_parent: device,
        h_new: 0x204,
        class: uapi::CLASS_MEMORY_LOCAL_USER,
        params_size: memory.len() as u32,
        ..Default::default()
    };
    assert_eq!(
        rm.call(Sel::RmAlloc, request, &mut memory, Some(&mut firmware))
            .0
            .status,
        0
    );
    assert_eq!(
        uapi::NvMemoryAllocParams::from_bytes(&memory)
            .unwrap()
            .owner,
        0x200
    );
    let map = uapi::RmMapMemory {
        h_client: 0x200,
        h_device: device,
        h_memory: 0x204,
        length: 4096,
        ..Default::default()
    };
    let (reply, scalars) = rm.call(Sel::RmMapMemory, map, &mut [], Some(&mut firmware));
    assert_eq!(reply.status, 0);
    assert_eq!(rm.client.mapping_cache(scalars[0] as u32), 2);
    let dma = uapi::RmMapMemoryDma {
        h_client: 0x200,
        h_device: device,
        h_dma: 0x203,
        h_memory: 0x204,
        length: 4096,
        ..Default::default()
    };
    let (mapped, _) = rm.call(Sel::RmMapMemoryDma, dma, &mut [], Some(&mut firmware));
    assert_eq!(mapped.status, 0);
    assert!(mapped.dma_offset >= 0x1000000000);
    assert_eq!(
        rm.free(0x200, device, 0x204),
        uapi::NvStatus::INVALID_STATE.0
    );
    let unmap = uapi::RmUnmapMemoryDma {
        h_client: 0x200,
        h_device: device,
        h_dma: 0x203,
        h_memory: 0x204,
        dma_offset: mapped.dma_offset,
        size: 4096,
        ..Default::default()
    };
    assert_eq!(
        rm.call(Sel::RmUnmapMemoryDma, unmap, &mut [], Some(&mut firmware))
            .0
            .status,
        0
    );
    let free = uapi::RmFree {
        h_root: 0x200,
        h_parent: device,
        h_object: 0x204,
        status: 0,
    };
    assert_eq!(
        rm.call(Sel::RmFree, free, &mut [], Some(&mut firmware))
            .0
            .status,
        0
    );
    assert_eq!(rm.maps.get(), 0);
    let args = uapi::NvMemoryAllocParams {
        owner: 0x200,
        size: 4096,
        alignment: 4096,
        attr: uapi::mem_attr::LOCATION_PCI
            | uapi::mem_attr::PHYSICALITY_CONTIGUOUS
            | uapi::mem_attr::COHERENCY_CACHED,
        ..Default::default()
    };
    rm.alloc(0x200, device, 0x205, uapi::CLASS_MEMORY_SYSTEM, args);
    let dma = uapi::RmMapMemoryDma {
        h_memory: 0x205,
        ..dma
    };
    assert_eq!(
        rm.call(Sel::RmMapMemoryDma, dma, &mut [], Some(&mut firmware))
            .0
            .status,
        0
    );
    assert_eq!(
        rm.free(0x200, device, 0x205),
        uapi::NvStatus::INVALID_STATE.0
    );
    rm.alloc(0x200, device, 0x206, uapi::CLASS_MEMORY_SYSTEM, args);
    firmware.io.fail_flush = true;
    let failed = uapi::RmMapMemoryDma {
        h_memory: 0x206,
        ..dma
    };
    assert_ne!(
        rm.call(Sel::RmMapMemoryDma, failed, &mut [], Some(&mut firmware))
            .0
            .status,
        0
    );
    assert_eq!(
        rm.free(0x200, device, 0x206),
        uapi::NvStatus::INVALID_STATE.0
    );
    firmware.io.fail_flush = false;
    let free = uapi::RmFree {
        h_root: 0x200,
        h_object: 0x200,
        ..Default::default()
    };
    assert_eq!(
        rm.call(Sel::RmFree, free, &mut [], Some(&mut firmware))
            .0
            .status,
        0
    );
    assert!(rm.client.close_gpu(Some(&mut firmware)));
}

#[test]
fn gpu_client_promotes_owned_roots_maps_doorbell_and_retires_on_close() {
    #[derive(Default)]
    struct Firmware {
        calls: Vec<(u32, u32, u32, u32)>,
        fail_free: bool,
    }
    impl FirmwareControl for Firmware {
        fn control(&mut self, _: u32, _: &mut [u8]) -> Result<(), uapi::NvStatus> {
            unreachable!()
        }
        fn gpu_open(&mut self) -> Result<u32, uapi::NvStatus> {
            Ok(0xc1d10000)
        }
        fn gpu_alloc(
            &mut self,
            root: u32,
            parent: u32,
            object: u32,
            class: u32,
            _: &mut [u8],
        ) -> Result<(), uapi::NvStatus> {
            self.calls.push((root, parent, object, class));
            Ok(())
        }
        fn gpu_free(&mut self, root: u32, parent: u32, object: u32) -> Result<(), uapi::NvStatus> {
            self.calls.push((root, parent, object, 0));
            if self.fail_free {
                Err(uapi::NvStatus::NOT_READY)
            } else {
                Ok(())
            }
        }
    }
    let mut rm = RmHarness::new();
    let (device, subdevice) = rm.hierarchy(0x200);
    let mut firmware = Firmware::default();
    let mut params = [0; uapi::NvVaspaceAllocParams::SIZE];
    uapi::NvVaspaceAllocParams {
        va_size: 1 << 40,
        big_page_size: 65536,
        ..Default::default()
    }
    .to_bytes(&mut params)
    .unwrap();
    let req = uapi::RmAlloc {
        h_root: 0x200,
        h_parent: device,
        h_new: 0x203,
        class: uapi::CLASS_VASPACE_FERMI,
        params_size: params.len() as u32,
        ..Default::default()
    };
    assert_eq!(
        rm.call(Sel::RmAlloc, req, &mut params, Some(&mut firmware))
            .0
            .status,
        0
    );
    assert_eq!(
        firmware.calls,
        [
            (0xc1d10000, 0xc1d10000, device, uapi::CLASS_DEVICE),
            (0xc1d10000, device, subdevice, uapi::CLASS_SUBDEVICE),
            (0xc1d10000, device, 0x203, uapi::CLASS_VASPACE_FERMI),
        ]
    );
    let req = uapi::RmAlloc {
        h_root: 0x200,
        h_parent: subdevice,
        h_new: 0x204,
        class: uapi::CLASS_TURING_USERMODE_A,
        ..Default::default()
    };
    assert_eq!(
        rm.call(Sel::RmAlloc, req, &mut [], Some(&mut firmware))
            .0
            .status,
        0
    );
    let map = uapi::RmMapMemory {
        h_client: 0x200,
        h_device: subdevice,
        h_memory: 0x204,
        length: 0x10000,
        ..Default::default()
    };
    let (_, scalars) = rm.call(Sel::RmMapMemory, map, &mut [], None);
    assert_eq!(rm.client.mapping_cache(scalars[0] as u32), 1);
    assert_eq!(rm.maps.get(), 1);
    firmware.fail_free = true;
    assert!(!rm.client.close_gpu(Some(&mut firmware)));
    assert_eq!(rm.maps.get(), 1);
    rm.client.revoke_cpu_mappings();
    assert_eq!(rm.maps.get(), 0);
    firmware.fail_free = false;
    assert!(rm.client.close_gpu(Some(&mut firmware)));
    let before = firmware.calls.len();
    assert!(rm.client.close_gpu(Some(&mut firmware)));
    assert_eq!(before, firmware.calls.len());
    drop(rm.client);
    assert_eq!(rm.maps.get(), 0);
}

struct RmHarness {
    inventory: Inventory,
    client: Client<TestMemory>,
    maps: Rc<core::cell::Cell<usize>>,
}

impl RmHarness {
    fn new() -> Self {
        let (mut io, _, _) = mock(PCI_MEMORY);
        let probe = crate::hal_pci::probe(&mut io).unwrap();
        let memory = TestMemory::default();
        let maps = memory.maps.clone();
        Self {
            inventory: Inventory::new(probe, &io.info()),
            client: Client::new(memory),
            maps,
        }
    }

    fn call<T: WireStruct>(
        &mut self,
        selector: Sel,
        request: T,
        params: &mut [u8],
        firmware: Option<&mut dyn FirmwareControl>,
    ) -> (T, [u64; 4]) {
        let inline = T::SIZE + params.len() <= uapi::IOKIT_MAX_INLINE_STRUCT;
        let request_len = if inline {
            T::SIZE + params.len()
        } else {
            T::SIZE
        };
        let mut input = vec![0; request_len];
        request.to_bytes(&mut input[..T::SIZE]).unwrap();
        if inline {
            input[T::SIZE..].copy_from_slice(params);
        }
        let size = [params.len() as u64, 0];
        let scalars: &[u64] = match selector {
            Sel::RmAlloc => &[0],
            Sel::RmControl => &size,
            _ => &[],
        };
        let mut output_scalars = [0; 4];
        let scalar_count = if selector == Sel::RmMapMemory { 4 } else { 0 };
        let layout =
            rm_dispatch::plan(selector, &input, scalars, request_len, scalar_count).unwrap();
        assert_eq!(layout.header_bytes, T::SIZE);
        assert_eq!(layout.response_bytes, request_len);
        assert_eq!(layout.params_bytes, params.len());
        assert_eq!(layout.params_address == 0, inline);

        let mut scratch = params.to_vec();
        let copy = self
            .client
            .dispatch(
                selector,
                &self.inventory,
                firmware,
                &mut input[..layout.header_bytes],
                &mut scratch,
                &mut output_scalars[..scalar_count],
            )
            .unwrap();
        if copy {
            params.copy_from_slice(&scratch);
        }
        (T::from_bytes(&input[..T::SIZE]).unwrap(), output_scalars)
    }

    fn alloc<T: WireStruct>(
        &mut self,
        root: u32,
        parent: u32,
        object: u32,
        class: u32,
        args: T,
    ) -> T {
        let mut params = vec![0; T::SIZE];
        args.to_bytes(&mut params).unwrap();
        let header = uapi::RmAlloc {
            h_root: root,
            h_parent: parent,
            h_new: object,
            class,
            params_size: params.len() as u32,
            ..Default::default()
        };
        let (reply, _) = self.call(Sel::RmAlloc, header, &mut params, None);
        assert_eq!(reply.status, 0);
        T::from_bytes(&params).unwrap()
    }

    fn hierarchy(&mut self, root: u32) -> (u32, u32) {
        let request = uapi::RmAlloc {
            h_root: root,
            h_new: root,
            class: uapi::CLASS_ROOT_CLIENT,
            ..Default::default()
        };
        let (reply, _) = self.call(Sel::RmAlloc, request, &mut [], None);
        assert_eq!((reply.h_root, reply.h_new, reply.status), (root, root, 0));
        let device = root + 1;
        let subdevice = root + 2;
        self.alloc(
            root,
            root,
            device,
            uapi::CLASS_DEVICE,
            uapi::Nv0080AllocParams {
                h_client_share: root,
                ..Default::default()
            },
        );
        self.alloc(
            root,
            device,
            subdevice,
            uapi::CLASS_SUBDEVICE,
            uapi::Nv2080AllocParams::default(),
        );
        (device, subdevice)
    }

    fn free(&mut self, root: u32, parent: u32, object: u32) -> u32 {
        let request = uapi::RmFree {
            h_root: root,
            h_parent: parent,
            h_object: object,
            status: u32::MAX,
        };
        self.call(Sel::RmFree, request, &mut [], None).0.status
    }
}

#[test]
fn rm_wire_card_version_alloc_control_free() {
    let mut rm = RmHarness::new();
    let layout =
        rm_dispatch::plan(Sel::OpenClient, &[], &[], 32 * uapi::CardInfo::SIZE, 0).unwrap();
    let mut card = vec![0; layout.response_bytes];
    rm.client
        .dispatch(
            Sel::OpenClient,
            &rm.inventory,
            None,
            &mut card,
            &mut [],
            &mut [],
        )
        .unwrap();
    let card = uapi::CardInfo::from_bytes(&card).unwrap();
    assert_eq!((card.valid, card.gpu_id, card.pci_info.bus), (1, 0x100, 1));
    assert_eq!(
        (card.pci_info.vendor_id, card.pci_info.device_id),
        (0x10de, 0x1f08)
    );
    assert_eq!((card.reg_size, card.fb_size), (16 << 20, 256 << 20));

    let version = uapi::RmApiVersion::with_version(uapi::DRIVER_VERSION);
    let (reply, _) = rm.call(Sel::NegotiateVersion, version, &mut [], None);
    assert_eq!(reply.reply, uapi::NV_RM_API_VERSION_REPLY_RECOGNIZED);
    assert_eq!(reply.version_str(), "580.178.04");
    let wrong = uapi::RmApiVersion::with_version(b"620.70.06");
    let (reply, _) = rm.call(Sel::NegotiateVersion, wrong, &mut [], None);
    assert_eq!(reply.reply, uapi::NV_RM_API_VERSION_REPLY_UNRECOGNIZED);
    assert_eq!(reply.version_str(), "580.178.04");
    let mut relaxed = uapi::RmApiVersion::with_version(b"580.0.0");
    relaxed.cmd = uapi::NV_RM_API_VERSION_CMD_RELAXED;
    assert_eq!(
        rm.call(Sel::NegotiateVersion, relaxed, &mut [], None)
            .0
            .reply,
        uapi::NV_RM_API_VERSION_REPLY_RECOGNIZED
    );

    let root = 0x200;
    let (device, subdevice) = rm.hierarchy(root);
    let mut name = [0; uapi::CtrlGpuNameString::SIZE];
    let request = uapi::RmControl {
        h_client: root,
        h_object: subdevice,
        cmd: uapi::CMD_GPU_GET_NAME_STRING,
        params_size: name.len() as u32,
        ..Default::default()
    };
    let (reply, _) = rm.call(Sel::RmControl, request, &mut name, None);
    assert_eq!(reply.status, 0);
    assert!(
        uapi::CtrlGpuNameString::from_bytes(&name)
            .unwrap()
            .as_str()
            .contains("RTX 2060")
    );
    assert_eq!(rm.free(root, device, subdevice), 0);
    assert_eq!(
        rm.call(Sel::RmControl, request, &mut name, None).0.status,
        uapi::NvStatus::INVALID_OBJECT_HANDLE.0
    );
    assert_eq!(rm.free(root, root, device), 0);
    assert_eq!(rm.free(root, 0, root), 0);
    assert_eq!(rm.free(root, 0, root), uapi::NvStatus::INVALID_CLIENT.0);

    let request = uapi::RmAlloc {
        class: uapi::CLASS_ROOT_CLIENT,
        ..Default::default()
    };
    let (reply, _) = rm.call(Sel::RmAlloc, request, &mut [], None);
    assert_eq!(
        (reply.h_root, reply.h_new, reply.status),
        (
            nv_core::rmapi::server::CLIENT_HANDLE_BASE,
            nv_core::rmapi::server::CLIENT_HANDLE_BASE,
            0
        )
    );
}

#[test]
fn rm_rejects_bad_struct_lengths_and_ool_ranges() {
    let short = [0; uapi::RmAlloc::SIZE - 1];
    assert_eq!(
        rm_dispatch::plan(Sel::RmAlloc, &short, &[0], 48, 0),
        Err(CallError::BadArgument)
    );
    assert_eq!(
        rm_dispatch::plan(Sel::OpenClient, &[], &[], 71, 0),
        Err(CallError::NoSpace)
    );
    assert_eq!(
        rm_dispatch::plan(Sel::OpenClient, &[], &[1], 72, 0),
        Err(CallError::BadArgument)
    );
    assert_eq!(
        rm_dispatch::plan(Sel::RmMapMemory, &[0; 56], &[], 56, 3),
        Err(CallError::BadArgument)
    );

    let mut req = uapi::RmControl::default();
    let mut top = [0; uapi::RmControl::SIZE];
    let cap = uapi::IOKIT_MAX_INLINE_STRUCT;
    req.params_size = (cap - top.len()) as u32;
    req.params = 0x4000;
    req.to_bytes(&mut top).unwrap();
    let scalars = [u64::from(req.params_size), 0];
    let mut inline = vec![0; cap];
    inline[..top.len()].copy_from_slice(&top);
    assert!(rm_dispatch::plan(Sel::RmControl, &inline, &scalars, cap, 0).is_ok());
    assert_eq!(
        rm_dispatch::plan(Sel::RmControl, &inline, &scalars, cap - 1, 0),
        Err(CallError::NoSpace)
    );
    assert_eq!(
        rm_dispatch::plan(Sel::RmControl, &top, &scalars, top.len(), 0),
        Err(CallError::BadArgument)
    );

    req.params_size += 1;
    req.to_bytes(&mut top).unwrap();
    let layout = rm_dispatch::plan(
        Sel::RmControl,
        &top,
        &[u64::from(req.params_size), 0],
        top.len(),
        0,
    )
    .unwrap();
    assert_eq!(layout.params_address, req.params);
    assert_eq!(layout.response_bytes, top.len());
    assert_eq!(
        rm_dispatch::plan(Sel::RmControl, &top, &scalars, top.len(), 0),
        Err(CallError::BadArgument)
    );
    for address in [0, u64::MAX - 2] {
        req.params = address;
        req.to_bytes(&mut top).unwrap();
        assert_eq!(
            rm_dispatch::plan(Sel::RmControl, &top, &[], top.len(), 0),
            Err(CallError::BadArgument)
        );
    }
    req.params = 0x4000;
    req.params_size = nv_core::rmapi::node::MAX_PARAMS as u32 + 1;
    req.to_bytes(&mut top).unwrap();
    assert_eq!(
        rm_dispatch::plan(Sel::RmControl, &top, &[], top.len(), 0),
        Err(CallError::BadArgument)
    );

    let mut rm = RmHarness::new();
    let root = 0x200;
    let (_, subdevice) = rm.hierarchy(root);
    let mut params = [0x55; uapi::CtrlBusPciInfo::SIZE - 1];
    let req = uapi::RmControl {
        h_client: root,
        h_object: subdevice,
        cmd: uapi::CMD_BUS_GET_PCI_INFO,
        params_size: params.len() as u32,
        ..Default::default()
    };
    assert_eq!(
        rm.call(Sel::RmControl, req, &mut params, None).0.status,
        uapi::NvStatus::INVALID_PARAM_STRUCT.0
    );
    assert!(params.iter().all(|&byte| byte == 0x55));
}

#[test]
fn rm_generated_handles_and_cpu_mappings_grow_past_256() {
    let mut rm = RmHarness::new();
    let root = 0x200;
    let (device, _) = rm.hierarchy(root);
    for i in 0..300 {
        let mut params = [0; uapi::NvMemoryAllocParams::SIZE];
        uapi::NvMemoryAllocParams {
            size: GSP_PAGE,
            ..Default::default()
        }
        .to_bytes(&mut params)
        .unwrap();
        let alloc = uapi::RmAlloc {
            h_root: root,
            h_parent: device,
            class: uapi::CLASS_MEMORY_SYSTEM,
            params_size: params.len() as u32,
            ..Default::default()
        };
        let (reply, _) = rm.call(Sel::RmAlloc, alloc, &mut params, None);
        assert_eq!(reply.status, 0);
        assert_eq!(
            reply.h_new,
            nv_core::rmapi::server::RESOURCE_HANDLE_BASE + i
        );
        let map = uapi::RmMapMemory {
            h_client: root,
            h_device: device,
            h_memory: reply.h_new,
            length: GSP_PAGE,
            ..Default::default()
        };
        assert_eq!(rm.call(Sel::RmMapMemory, map, &mut [], None).0.status, 0);
    }
    assert_eq!(rm.maps.get(), 300);
    assert_eq!(rm.free(root, 0, root), 0);
    assert_eq!(rm.maps.get(), 0);
}

#[test]
fn rm_cpu_mapping_sharing_and_close_revoke_slots() {
    let mut rm = RmHarness::new();
    let root = 0x200;
    let second = 0x300;
    let (device, _) = rm.hierarchy(root);
    let (other_device, _) = rm.hierarchy(second);
    let memory = root + 3;
    let duplicated = second + 3;
    let mem = rm.alloc(
        root,
        device,
        memory,
        uapi::CLASS_MEMORY_SYSTEM,
        uapi::NvMemoryAllocParams {
            size: 2 * GSP_PAGE - 1,
            ..Default::default()
        },
    );
    assert_eq!(
        (mem.size, mem.limit, mem.address),
        (2 * GSP_PAGE, 2 * GSP_PAGE - 1, 0)
    );

    let dup = uapi::RmDupObject {
        h_client: second,
        h_parent: other_device,
        h_object: duplicated,
        h_client_src: root,
        h_object_src: memory,
        ..Default::default()
    };
    assert_eq!(
        rm.call(Sel::RmDupObject, dup, &mut [], None).0.status,
        uapi::NvStatus::INSUFFICIENT_PERMISSIONS.0
    );
    let share = uapi::RmShareObject {
        h_client: root,
        h_object: memory,
        share_policy: uapi::RsSharePolicy {
            share_type: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(
        rm.call(Sel::RmShareObject, share, &mut [], None).0.status,
        0
    );
    assert_eq!(rm.call(Sel::RmDupObject, dup, &mut [], None).0.status, 0);

    let map = uapi::RmMapMemory {
        h_client: root,
        h_device: device,
        h_memory: memory,
        offset: GSP_PAGE,
        length: GSP_PAGE,
        flags: 1,
        ..Default::default()
    };
    let mut bad_map = map;
    bad_map.length = u64::MAX;
    let (reply, scalars) = rm.call(Sel::RmMapMemory, bad_map, &mut [], None);
    assert_eq!(reply.status, uapi::NvStatus::INVALID_LIMIT.0);
    assert_eq!(scalars, [0; 4]);

    let (reply, scalars) = rm.call(Sel::RmMapMemory, map, &mut [], None);
    let scalars = uapi::RmMapMemoryScalars::from_array(scalars);
    let cookie = scalars.map_cookie as u32;
    assert_eq!(reply.status, 0);
    assert_eq!(reply.p_linear_address, scalars.out_address_key);
    assert!(rm.client.mapping(cookie).unwrap().1);

    let mut foreign = RmHarness::new();
    foreign.hierarchy(root);
    assert!(foreign.client.mapping(cookie).is_none());
    assert_eq!(
        foreign.call(Sel::RmMapMemory, map, &mut [], None).0.status,
        uapi::NvStatus::INVALID_OBJECT_HANDLE.0
    );

    let unmap = uapi::RmUnmapMemory {
        h_client: root,
        h_device: device,
        h_memory: memory,
        p_linear_address: scalars.out_address_key,
        ..Default::default()
    };
    assert_eq!(
        rm.call(Sel::RmUnmapMemory, unmap, &mut [], None).0.status,
        0
    );
    assert!(rm.client.mapping(cookie).is_none());
    assert_eq!(rm.maps.get(), 0);

    assert_eq!(rm.call(Sel::RmMapMemory, map, &mut [], None).0.status, 0);
    assert_eq!(rm.free(root, 0, root), 0);
    assert_eq!(rm.maps.get(), 0);
    let alias = uapi::RmMapMemory {
        h_client: second,
        h_device: other_device,
        h_memory: duplicated,
        ..map
    };
    assert_eq!(rm.call(Sel::RmMapMemory, alias, &mut [], None).0.status, 0);
    let remaining_maps = rm.maps.clone();
    assert_eq!(remaining_maps.get(), 1);
    drop(rm);
    assert_eq!(remaining_maps.get(), 0);
}

#[test]
fn rm_large_control_uses_live_session_and_matching_rpc_reply() {
    let (io, dma, hw) = mock(PCI_MEMORY);
    let outcome = bring_up(io, dma, 9, true, &firmware_fixture()).unwrap();
    let mut session = outcome.session.unwrap();
    let mut rm = RmHarness::new();
    rm.inventory.gsp = outcome.info;
    let root = 0x200;
    let (_, subdevice) = rm.hierarchy(root);

    let mut params = vec![0x77; uapi::power_ctrl::PWR_MONITOR_STATUS_SIZE];
    let request = uapi::RmControl {
        h_client: root,
        h_object: subdevice,
        cmd: uapi::CMD_PMGR_PWR_MONITOR_GET_STATUS,
        params: 0x4000,
        params_size: params.len() as u32,
        ..Default::default()
    };
    let (reply, _) = rm.call(Sel::RmControl, request, &mut params, None);
    assert_eq!(reply.status, uapi::NvStatus::NOT_SUPPORTED.0);
    assert!(params.iter().all(|&byte| byte == 0x77));

    // Five pages per request, enough calls for both queues to wrap.
    for _ in 0..20 {
        let (reply, _) = rm.call(Sel::RmControl, request, &mut params, Some(&mut session));
        assert_eq!(reply.status, 0);
        assert_eq!(uapi::power_ctrl::parse_total_gpu_mw(&params), Some(18_500));
    }
    assert_eq!(
        hw.borrow()
            .events
            .iter()
            .filter(|event| **event == Event::Rpc(function::GSP_RM_CONTROL))
            .count(),
        20
    );
    session.stop().unwrap();
}

#[test]
fn rm_event_selectors_track_ids_and_return_an_empty_queue() {
    let mut rm = RmHarness::new();
    let root = 0x200;
    let (device, _) = rm.hierarchy(root);
    let (event, _) = rm.call(
        Sel::AllocOsEvent,
        uapi::AllocOsEvent {
            h_client: root,
            h_device: device,
            ..Default::default()
        },
        &mut [],
        None,
    );
    assert_eq!(event.status, 0);
    assert_ne!(event.fd, 0);
    assert_eq!(
        uapi::NvdMemoryCookie::from_raw(uapi::NVD_MEM_TYPE_EVENT_QUEUE),
        Some(uapi::NvdMemoryCookie::EventQueue)
    );
    let (reply, _) = rm.call(
        Sel::RmGetEventData,
        uapi::RmGetEventData {
            p_event: u64::MAX,
            more_events: 1,
            ..Default::default()
        },
        &mut [],
        None,
    );
    assert_eq!((reply.status, reply.more_events), (0, 0));
    let free = uapi::FreeOsEvent {
        h_client: root,
        h_device: device,
        fd: event.fd,
        status: 0,
    };
    assert_eq!(rm.call(Sel::FreeOsEvent, free, &mut [], None).0.status, 0);
    assert_eq!(
        rm.call(Sel::FreeOsEvent, free, &mut [], None).0.status,
        uapi::NvStatus::INVALID_EVENT.0
    );
    assert_eq!(
        rm_dispatch::plan(Sel::StageFirmware, &[], &[0], 0, 1),
        Err(CallError::Unsupported)
    );
}
