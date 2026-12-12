//! RM Control (`0x2a`) command IDs and telemetry/info parameter codecs (R580 ABI).
//!
//! Sources: [`core/nv-core/src/rmapi/gpu.rs`](../../../../core/nv-core/src/rmapi/gpu.rs),
//! [`nvml_ctrl.rs`](../../../../core/nv-core/src/rmapi/nvml_ctrl.rs), and
//! [`abi_tests.rs`](../../../../core/nv-core/src/rmapi/abi_tests.rs).

use crate::wire::{check_len, rd_u32, wr_u32, WireError, WireStruct};
use core::mem::{align_of, offset_of, size_of};

/// Client control commands (`NV0000_CTRL_CMD_*`, [`client.rs:37-62`](../../../../core/nv-core/src/rmapi/client.rs#L37-L62))
pub const CMD_SYSTEM_GET_BUILD_VERSION: u32 = 0x0000_0101;
pub const CMD_SYSTEM_GET_BUILD_VERSION_V2: u32 = 0x0000_013e;

/// Device control commands (`NV0080_CTRL_CMD_*`)
pub const CMD_GPU_NUM_SUBDEVICES: u32 = 0x0080_0280;
pub const CMD_GPU_GET_CLASSLIST_V2: u32 = 0x0080_0292;
pub const CMD_DMA_GET_VA_CAPS: u32 = 0x0080_1806;
pub const CMD_FIFO_GET_CHANNELLIST: u32 = 0x0080_170d;

/// Channel controls: core/nv-core/src/rmapi/channel.rs::{schedule,work_submit_token}.
pub const CMD_TSG_GPFIFO_SCHEDULE: u32 = 0xa06c_0101;
pub const CMD_GPFIFO_GET_WORK_SUBMIT_TOKEN: u32 = 0xc36f_0108;

/// Subdevice control commands (`NV2080_CTRL_CMD_*`, [`gpu.rs:137-308`](../../../../core/nv-core/src/rmapi/gpu.rs#L137-L308))
pub const CMD_GPU_GET_NAME_STRING: u32 = 0x2080_0110;
pub const CMD_GPU_GET_SHORT_NAME_STRING: u32 = 0x2080_0111;
pub const CMD_GPU_GET_SIMULATION_INFO: u32 = 0x2080_0119;
pub const CMD_GPU_GET_ENGINES: u32 = 0x2080_0123;
pub const CMD_GPU_GET_ENGINE_CLASSLIST: u32 = 0x2080_0124;
pub const CMD_THERMAL_SYSTEM_EXECUTE_V2: u32 = 0x2080_0513;
pub const CMD_FB_GET_INFO_V2: u32 = 0x2080_1303;
pub const CMD_MC_GET_ARCH_INFO: u32 = 0x2080_1701;
pub const CMD_MC_GET_MANUFACTURER: u32 = 0x2080_1703;
pub const CMD_BUS_GET_PCI_INFO: u32 = 0x2080_1801;
pub const CMD_BUS_GET_PCI_BAR_INFO: u32 = 0x2080_1803;
pub const CMD_BUS_GET_PCI_INFO_V2: u32 = 0x2080_183c;
pub const CMD_CLK_GET_DOMAINS: u32 = 0x2080_9001;
pub const CMD_CLK_GET_INFO_V2: u32 = 0x2080_9004;
pub const CMD_PERF_GET_CURRENT_PSTATE_INDEX: u32 = 0x2080_a009;
pub const CMD_PERF_GET_UTILIZATION_V2: u32 = 0x2080_a097;
pub const CMD_PMGR_PWR_MONITOR_GET_STATUS: u32 = 0x2080_a613;
pub const CMD_PMGR_PWR_POLICY_IDX_LIMIT_ARB_OUTPUT_GET: u32 = 0x2080_a61f;

/// Architecture family codes (`MC_ARCH_INFO::architecture`, `core/nv-core/src/gpu/chip_arch.rs`).
pub const ARCH_TURING: u32 = 0x160;
pub const IMPL_TU106: u32 = 0x06;

/// `NV2080_CTRL_GPU_GET_NAME_STRING_PARAMS` (R580 = 132 B, [`gpu.rs:3368-3432`](../../../../core/nv-core/src/rmapi/gpu.rs#L3368-L3432),
/// [`abi_tests.rs:124`](../../../../core/nv-core/src/rmapi/abi_tests.rs#L124)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct CtrlGpuNameString {
    pub flags: u32,
    pub name: [u8; 128],
}

impl Default for CtrlGpuNameString {
    fn default() -> Self {
        Self {
            flags: 0,
            name: [0; 128],
        }
    }
}

impl CtrlGpuNameString {
    pub fn as_str(&self) -> &str {
        let len = self
            .name
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(self.name.len());
        core::str::from_utf8(&self.name[..len]).unwrap_or("")
    }

    pub fn set_ascii(&mut self, s: &str) {
        self.name.fill(0);
        let bytes = s.as_bytes();
        let n = bytes.len().min(self.name.len().saturating_sub(1));
        self.name[..n].copy_from_slice(&bytes[..n]);
    }
}

impl WireStruct for CtrlGpuNameString {
    const SIZE: usize = 132;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        wr_u32(out, 0, self.flags);
        out[4..132].copy_from_slice(&self.name);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        let mut name = [0u8; 128];
        name.copy_from_slice(&bytes[4..132]);
        Ok(Self {
            flags: rd_u32(bytes, 0),
            name,
        })
    }
}

/// `NV2080_CTRL_GPU_GET_SHORT_NAME_STRING_PARAMS` (64 B, [`gpu.rs:3434-3438`](../../../../core/nv-core/src/rmapi/gpu.rs#L3434-L3438)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct CtrlGpuShortNameString {
    pub name: [u8; 64],
}

impl Default for CtrlGpuShortNameString {
    fn default() -> Self {
        Self { name: [0; 64] }
    }
}

impl CtrlGpuShortNameString {
    pub fn as_str(&self) -> &str {
        let len = self
            .name
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(self.name.len());
        core::str::from_utf8(&self.name[..len]).unwrap_or("")
    }

    pub fn set_ascii(&mut self, s: &str) {
        self.name.fill(0);
        let bytes = s.as_bytes();
        let n = bytes.len().min(self.name.len().saturating_sub(1));
        self.name[..n].copy_from_slice(&bytes[..n]);
    }
}

impl WireStruct for CtrlGpuShortNameString {
    const SIZE: usize = 64;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        out.copy_from_slice(&self.name);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        let mut name = [0u8; 64];
        name.copy_from_slice(bytes);
        Ok(Self { name })
    }
}

/// `NV2080_CTRL_MC_GET_ARCH_INFO_PARAMS` (16 B, [`gpu.rs:3309-3317`](../../../../core/nv-core/src/rmapi/gpu.rs#L3309-L3317)).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct CtrlMcArchInfo {
    pub architecture: u32,
    pub implementation: u32,
    pub revision: u32,
    pub subrevision: u8,
    pub _pad: [u8; 3],
}

impl CtrlMcArchInfo {
    pub const fn arch_family_name(&self) -> &'static str {
        match self.architecture {
            0x110..=0x12f => "Maxwell",
            0x130..=0x13f => "Pascal",
            0x140..=0x15f => "Volta",
            0x160..=0x16f => "Turing",
            0x170..=0x17f => "Ampere",
            0x180..=0x18f => "Hopper",
            0x190..=0x19f => "Ada Lovelace",
            0x1a0..=0x1bf => "Blackwell",
            _ => "Unknown",
        }
    }
}

impl WireStruct for CtrlMcArchInfo {
    const SIZE: usize = 16;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        out.fill(0);
        wr_u32(out, 0, self.architecture);
        wr_u32(out, 4, self.implementation);
        wr_u32(out, 8, self.revision);
        out[12] = self.subrevision;
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        Ok(Self {
            architecture: rd_u32(bytes, 0),
            implementation: rd_u32(bytes, 4),
            revision: rd_u32(bytes, 8),
            subrevision: bytes[12],
            _pad: [bytes[13], bytes[14], bytes[15]],
        })
    }
}

/// `NV2080_CTRL_BUS_GET_PCI_INFO_PARAMS` (16 B, [`gpu.rs:3319-3326`](../../../../core/nv-core/src/rmapi/gpu.rs#L3319-L3326)).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct CtrlBusPciInfo {
    /// Lower 16 bits: vendor ID (`0x10de`), upper 16 bits: device ID (`0x1f08`).
    pub pci_device_id: u32,
    pub pci_sub_system_id: u32,
    pub pci_revision_id: u32,
    pub pci_ext_device_id: u32,
}

impl WireStruct for CtrlBusPciInfo {
    const SIZE: usize = 16;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        wr_u32(out, 0, self.pci_device_id);
        wr_u32(out, 4, self.pci_sub_system_id);
        wr_u32(out, 8, self.pci_revision_id);
        wr_u32(out, 12, self.pci_ext_device_id);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        Ok(Self {
            pci_device_id: rd_u32(bytes, 0),
            pci_sub_system_id: rd_u32(bytes, 4),
            pci_revision_id: rd_u32(bytes, 8),
            pci_ext_device_id: rd_u32(bytes, 12),
        })
    }
}

/// `NV2080_CTRL_FB_INFO` index constants (`gpu.rs:3656-3705`).
pub mod fb_info_index {
    pub const BAR1_SIZE: u32 = 0x05;
    pub const RAM_SIZE: u32 = 0x08;
    pub const HEAP_SIZE: u32 = 0x09;
    pub const BUS_WIDTH: u32 = 0x0b;
    pub const RAM_TYPE: u32 = 0x0d;
    pub const HEAP_FREE: u32 = 0x16;
}

/// One entry in `NV2080_CTRL_FB_GET_INFO_V2_PARAMS::fbInfoList` (8 B).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct CtrlFbInfoEntry {
    pub index: u32,
    pub data: u32,
}

/// Maximum entries in `NV2080_CTRL_FB_GET_INFO_V2_PARAMS` (`gpu.rs:3634`, 1028 B = 4 + 128 * 8).
pub const FB_INFO_MAX_LIST_SIZE: usize = 128;

/// `NV2080_CTRL_FB_GET_INFO_V2_PARAMS` (1028 B).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct CtrlFbGetInfoV2 {
    pub fb_info_list_size: u32,
    pub fb_info_list: [CtrlFbInfoEntry; FB_INFO_MAX_LIST_SIZE],
}

impl Default for CtrlFbGetInfoV2 {
    fn default() -> Self {
        Self {
            fb_info_list_size: 0,
            fb_info_list: [CtrlFbInfoEntry::default(); FB_INFO_MAX_LIST_SIZE],
        }
    }
}

impl CtrlFbGetInfoV2 {
    pub fn with_indices(indices: &[u32]) -> Self {
        let mut s = Self::default();
        let n = indices.len().min(FB_INFO_MAX_LIST_SIZE);
        s.fb_info_list_size = n as u32;
        for (i, &idx) in indices.iter().take(n).enumerate() {
            s.fb_info_list[i].index = idx;
        }
        s
    }

    pub fn find(&self, index: u32) -> Option<u32> {
        let n = (self.fb_info_list_size as usize).min(FB_INFO_MAX_LIST_SIZE);
        self.fb_info_list[..n]
            .iter()
            .find(|e| e.index == index)
            .map(|e| e.data)
    }
}

impl WireStruct for CtrlFbGetInfoV2 {
    const SIZE: usize = 1028;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        wr_u32(out, 0, self.fb_info_list_size);
        for (i, e) in self.fb_info_list.iter().enumerate() {
            wr_u32(out, 4 + i * 8, e.index);
            wr_u32(out, 8 + i * 8, e.data);
        }
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        let mut s = Self {
            fb_info_list_size: rd_u32(bytes, 0),
            ..Self::default()
        };
        for (i, slot) in s.fb_info_list.iter_mut().enumerate() {
            slot.index = rd_u32(bytes, 4 + i * 8);
            slot.data = rd_u32(bytes, 8 + i * 8);
        }
        Ok(s)
    }
}

/// Constants and helpers for `0x2080_0513` (`NV2080_CTRL_CMD_THERMAL_SYSTEM_EXECUTE_V2`, 1432 B).
/// Layout verified from [`nvml_ctrl.rs:2231-2254`](../../../../core/nv-core/src/rmapi/nvml_ctrl.rs#L2231-L2254).
pub mod thermal_exec_v2 {
    use super::*;

    pub const SIZE: usize = 1432;
    pub const CLIENT_API_VERSION: u32 = 1;
    pub const INSTRUCTION_SIZE: u32 = 0x2c; // 44 B
    pub const OPCODE_GET_CURRENT_TEMP: u32 = 0x1500;
    pub const MAX_INSTRUCTIONS: usize = 32;

    pub fn build_temp_query(buf: &mut [u8]) -> Result<(), WireError> {
        check_len(buf, SIZE)?;
        buf.fill(0);
        wr_u32(buf, 0, CLIENT_API_VERSION);
        wr_u32(buf, 8, INSTRUCTION_SIZE);
        wr_u32(buf, 20, 1); // executeCount = 1
        // Instruction 0 at offset 24: opcode @ +8, arg @ +12
        wr_u32(buf, 24 + 8, OPCODE_GET_CURRENT_TEMP);
        wr_u32(buf, 24 + 12, 0);
        Ok(())
    }

    pub fn parse_temp_c(buf: &[u8]) -> Option<u32> {
        if buf.len() < SIZE || rd_u32(buf, 0) != CLIENT_API_VERSION || rd_u32(buf, 8) != INSTRUCTION_SIZE {
            return None;
        }
        let count = (rd_u32(buf, 20) as usize).min(MAX_INSTRUCTIONS);
        for i in 0..count {
            let base = 24 + 44 * i;
            if rd_u32(buf, base) != 0 || rd_u32(buf, base + 4) == 0 {
                continue;
            }
            if rd_u32(buf, base + 8) == OPCODE_GET_CURRENT_TEMP && rd_u32(buf, base + 12) == 0 {
                let temp = rd_u32(buf, base + 16);
                if (1..=150).contains(&temp) {
                    return Some(temp);
                }
            }
        }
        None
    }
}

/// Constants and helpers for `0x2080_a613` (`NV2080_CTRL_CMD_PMGR_PWR_MONITOR_GET_STATUS`, 16,916 B)
/// and `0x2080_a61f` (`NV2080_CTRL_CMD_PMGR_PWR_POLICY_IDX_LIMIT_ARB_OUTPUT_GET`, 8 B).
/// Layout verified from [`nvml_ctrl.rs:2271-2297`](../../../../core/nv-core/src/rmapi/nvml_ctrl.rs#L2271-L2297).
pub mod power_ctrl {
    use super::*;

    pub const PWR_MONITOR_STATUS_SIZE: usize = 16_916;
    pub const PWR_MONITOR_TOTAL_GPU_MW_OFF: usize = 0x08;
    pub const PWR_LIMIT_GET_SIZE: usize = 8;
    pub const PWR_LIMIT_MW_OFF: usize = 0x04;

    pub fn parse_total_gpu_mw(buf: &[u8]) -> Option<u32> {
        if buf.len() < 16 {
            return None;
        }
        let mw = rd_u32(buf, PWR_MONITOR_TOTAL_GPU_MW_OFF);
        (100..=1_500_000).contains(&mw).then_some(mw)
    }

    pub fn parse_limit_mw(buf: &[u8]) -> Option<u32> {
        if buf.len() < PWR_LIMIT_GET_SIZE {
            return None;
        }
        let mw = rd_u32(buf, PWR_LIMIT_MW_OFF);
        (1_000..=1_500_000).contains(&mw).then_some(mw)
    }
}

/// Constants and helpers for `0x2080_9004` (`NV2080_CTRL_CMD_CLK_GET_INFO_V2`, 1,544 B).
/// Layout verified from [`gpu.rs:10567-10604`](../../../../core/nv-core/src/rmapi/gpu.rs#L10567-L10604)
/// and [`nvml_ctrl.rs:2299-2325`](../../../../core/nv-core/src/rmapi/nvml_ctrl.rs#L2299-L2325).
pub mod clk_info_v2 {
    use super::*;

    pub const SIZE: usize = 1544; // 8 + 32 * 48
    pub const ENTRY_BYTES: usize = 48;
    pub const MAX_DOMAINS: usize = 32;
    pub const DOMAIN_GPC: u32 = 0x0000_0001;
    pub const DOMAIN_XBAR: u32 = 0x0000_0002;
    pub const DOMAIN_SYS: u32 = 0x0000_0004;
    pub const DOMAIN_MCLK: u32 = 0x0000_0010;

    pub fn build_query(buf: &mut [u8], domains: &[u32]) -> Result<(), WireError> {
        check_len(buf, SIZE)?;
        buf.fill(0);
        let n = domains.len().min(31);
        wr_u32(buf, 4, n as u32);
        for (i, &dom) in domains.iter().take(n).enumerate() {
            let base = 8 + i * ENTRY_BYTES;
            wr_u32(buf, base + 4, dom);
        }
        Ok(())
    }

    pub fn parse_clocks_khz(buf: &[u8]) -> (Option<u32>, Option<u32>) {
        if buf.len() < 8 {
            return (None, None);
        }
        let count = (rd_u32(buf, 4) as usize).min(31);
        if 8 + count * ENTRY_BYTES > buf.len() {
            return (None, None);
        }
        let mut gpc = None;
        let mut mclk = None;
        for i in 0..count {
            let base = 8 + i * ENTRY_BYTES;
            let dom = rd_u32(buf, base + 4);
            let freq = rd_u32(buf, base + 8);
            if freq == 0 {
                continue;
            }
            match dom {
                DOMAIN_GPC => gpc = Some(freq),
                DOMAIN_MCLK => mclk = Some(freq),
                _ => {}
            }
        }
        (gpc, mclk)
    }
}

/// Constants and helpers for `0x2080_a097` (`NV2080_CTRL_CMD_PERF_GET_UTILIZATION_V2`, 1,168 B).
/// Layout verified from [`nvml_ctrl.rs:2327-2346`](../../../../core/nv-core/src/rmapi/nvml_ctrl.rs#L2327-L2346).
pub mod perf_util_v2 {
    use super::*;

    pub const SIZE: usize = 1168;
    pub const DOMAIN_GPU: u32 = 0x1;
    pub const DOMAIN_MEM: u32 = 0x10;
    pub const VALID_FLAG_OFF: usize = 0x48c;

    pub fn parse_utilization_pct(buf: &[u8]) -> (Option<u32>, Option<u32>) {
        if buf.len() < SIZE || rd_u32(buf, VALID_FLAG_OFF) == 0 {
            return (None, None);
        }
        let count = (rd_u32(buf, 0) as usize).min(32);
        let mut gpu = None;
        let mut mem = None;
        for i in 0..count {
            let dom = rd_u32(buf, 4 + 16 * i);
            let pct = rd_u32(buf, 8 + 16 * i).min(100);
            match dom {
                DOMAIN_GPU => gpu = Some(pct),
                DOMAIN_MEM => mem = Some(pct),
                _ => {}
            }
        }
        (gpu, mem)
    }
}

const _: () = {
    assert!(size_of::<CtrlGpuNameString>() == 132);
    assert!(offset_of!(CtrlGpuNameString, flags) == 0);
    assert!(offset_of!(CtrlGpuNameString, name) == 4);

    assert!(size_of::<CtrlGpuShortNameString>() == 64);

    assert!(size_of::<CtrlMcArchInfo>() == 16);
    assert!(align_of::<CtrlMcArchInfo>() == 4);
    assert!(offset_of!(CtrlMcArchInfo, architecture) == 0);
    assert!(offset_of!(CtrlMcArchInfo, implementation) == 4);
    assert!(offset_of!(CtrlMcArchInfo, revision) == 8);
    assert!(offset_of!(CtrlMcArchInfo, subrevision) == 12);

    assert!(size_of::<CtrlBusPciInfo>() == 16);
    assert!(offset_of!(CtrlBusPciInfo, pci_device_id) == 0);
    assert!(offset_of!(CtrlBusPciInfo, pci_ext_device_id) == 12);

    assert!(size_of::<CtrlFbInfoEntry>() == 8);
    assert!(size_of::<CtrlFbGetInfoV2>() == 1028);
    assert!(offset_of!(CtrlFbGetInfoV2, fb_info_list_size) == 0);
    assert!(offset_of!(CtrlFbGetInfoV2, fb_info_list) == 4);
};
