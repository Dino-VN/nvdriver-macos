//! `#[repr(C)]` RM API wire headers matching [`core/nv-core-abi`](../../../../core/nv-core-abi/src/lib.rs)
//! and [`core/nv-core/src/rmapi/node.rs`](../../../../core/nv-core/src/rmapi/node.rs).

use core::mem::{align_of, offset_of, size_of};

/// Supported NVIDIA RM ABI version string (`core/nv-core-abi/src/lib.rs:47`).
pub const DRIVER_VERSION: &[u8] = b"580.178.04";

/// `nv_ioctl_version_t` `cmd` for querying/checking version match.
pub const NV_RM_API_VERSION_CMD_STRICT: u32 = 0;
pub const NV_RM_API_VERSION_CMD_RELAXED: u32 = b'1' as u32;
pub const NV_RM_API_VERSION_CMD_QUERY: u32 = b'2' as u32;

pub const NV_RM_API_VERSION_REPLY_UNRECOGNIZED: u32 = 0;
pub const NV_RM_API_VERSION_REPLY_RECOGNIZED: u32 = 1;

/// Wire codec error for byte slice round-trips.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireError {
    Length { expected: usize, actual: usize },
}

/// Trait for safe, zero-padding byte encoding and decoding of fixed-size `#[repr(C)]` headers.
pub trait WireStruct: Sized + Copy {
    const SIZE: usize;
    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError>;
    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError>;
}

#[inline]
pub(crate) fn check_len(bytes: &[u8], expected: usize) -> Result<(), WireError> {
    if bytes.len() == expected {
        Ok(())
    } else {
        Err(WireError::Length {
            expected,
            actual: bytes.len(),
        })
    }
}

#[inline]
pub(crate) fn rd_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

#[inline]
pub(crate) fn rd_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline]
pub(crate) fn rd_i32(b: &[u8], off: usize) -> i32 {
    i32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline]
pub(crate) fn rd_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}

#[inline]
pub(crate) fn wr_u16(b: &mut [u8], off: usize, v: u16) {
    b[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

#[inline]
pub(crate) fn wr_u32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

#[inline]
pub(crate) fn wr_i32(b: &mut [u8], off: usize, v: i32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

#[inline]
pub(crate) fn wr_u64(b: &mut [u8], off: usize, v: u64) {
    b[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

/// `nv_pci_info_t` (12 B, `core/nv-core-abi/src/lib.rs:49-58`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct PciInfo {
    pub domain: u32,
    pub bus: u8,
    pub slot: u8,
    pub function: u8,
    pub _pad: u8,
    pub vendor_id: u16,
    pub device_id: u16,
}

impl WireStruct for PciInfo {
    const SIZE: usize = 12;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        out.fill(0);
        wr_u32(out, 0, self.domain);
        out[4] = self.bus;
        out[5] = self.slot;
        out[6] = self.function;
        wr_u16(out, 8, self.vendor_id);
        wr_u16(out, 10, self.device_id);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        Ok(Self {
            domain: rd_u32(bytes, 0),
            bus: bytes[4],
            slot: bytes[5],
            function: bytes[6],
            _pad: bytes[7],
            vendor_id: rd_u16(bytes, 8),
            device_id: rd_u16(bytes, 10),
        })
    }
}

/// `nv_ioctl_card_info_t` (72 B, `core/nv-core-abi/src/lib.rs:116-128`).
/// Returned as an array by `NvdSelector::OpenClient` (selector 0).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct CardInfo {
    pub valid: u8,
    pub _pad0: [u8; 3],
    pub pci_info: PciInfo,
    pub gpu_id: u32,
    pub interrupt_line: u16,
    pub _pad1: u16,
    pub reg_address: u64,
    pub reg_size: u64,
    pub fb_address: u64,
    pub fb_size: u64,
    pub minor_number: u32,
    pub dev_name: [u8; 10],
    pub _pad2: [u8; 2],
}

impl WireStruct for CardInfo {
    const SIZE: usize = 72;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        out.fill(0);
        out[0] = self.valid;
        self.pci_info.to_bytes(&mut out[4..16])?;
        wr_u32(out, 16, self.gpu_id);
        wr_u16(out, 20, self.interrupt_line);
        wr_u64(out, 24, self.reg_address);
        wr_u64(out, 32, self.reg_size);
        wr_u64(out, 40, self.fb_address);
        wr_u64(out, 48, self.fb_size);
        wr_u32(out, 56, self.minor_number);
        out[60..70].copy_from_slice(&self.dev_name);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        let mut dev_name = [0u8; 10];
        dev_name.copy_from_slice(&bytes[60..70]);
        Ok(Self {
            valid: bytes[0],
            _pad0: [bytes[1], bytes[2], bytes[3]],
            pci_info: PciInfo::from_bytes(&bytes[4..16])?,
            gpu_id: rd_u32(bytes, 16),
            interrupt_line: rd_u16(bytes, 20),
            _pad1: rd_u16(bytes, 22),
            reg_address: rd_u64(bytes, 24),
            reg_size: rd_u64(bytes, 32),
            fb_address: rd_u64(bytes, 40),
            fb_size: rd_u64(bytes, 48),
            minor_number: rd_u32(bytes, 56),
            dev_name,
            _pad2: [bytes[70], bytes[71]],
        })
    }
}

/// `nv_ioctl_rm_api_version_t` (72 B, `core/nv-core-abi/src/lib.rs:277-282`).
/// Used by `NvdSelector::NegotiateVersion` (selector 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct RmApiVersion {
    pub cmd: u32,
    pub reply: u32,
    pub version_string: [u8; 64],
}

impl Default for RmApiVersion {
    fn default() -> Self {
        Self {
            cmd: 0,
            reply: 0,
            version_string: [0; 64],
        }
    }
}

impl RmApiVersion {
    /// Constructs a strict version-check request (`DRIVER_VERSION`).
    pub fn with_version(version: &[u8]) -> Self {
        let mut s = Self::default();
        let n = version.len().min(s.version_string.len().saturating_sub(1));
        s.version_string[..n].copy_from_slice(&version[..n]);
        s
    }

    pub fn version_str(&self) -> &str {
        let len = self
            .version_string
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(self.version_string.len());
        core::str::from_utf8(&self.version_string[..len]).unwrap_or("")
    }
}

impl WireStruct for RmApiVersion {
    const SIZE: usize = 72;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        out.fill(0);
        wr_u32(out, 0, self.cmd);
        wr_u32(out, 4, self.reply);
        out[8..72].copy_from_slice(&self.version_string);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        let mut version_string = [0u8; 64];
        version_string.copy_from_slice(&bytes[8..72]);
        Ok(Self {
            cmd: rd_u32(bytes, 0),
            reply: rd_u32(bytes, 4),
            version_string,
        })
    }
}

/// `NVOS64_PARAMETERS` (`RmAlloc`, 48 B, `core/nv-core-abi/src/lib.rs:522-533`).
/// Used by `NvdSelector::RmAlloc` (selector 2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct RmAlloc {
    pub h_root: u32,
    pub h_parent: u32,
    pub h_new: u32,
    pub class: u32,
    pub params: u64,
    pub rights: u64,
    pub params_size: u32,
    pub flags: u32,
    pub status: u32,
    pub _pad: u32,
}

impl WireStruct for RmAlloc {
    const SIZE: usize = 48;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        out.fill(0);
        wr_u32(out, 0, self.h_root);
        wr_u32(out, 4, self.h_parent);
        wr_u32(out, 8, self.h_new);
        wr_u32(out, 12, self.class);
        wr_u64(out, 16, self.params);
        wr_u64(out, 24, self.rights);
        wr_u32(out, 32, self.params_size);
        wr_u32(out, 36, self.flags);
        wr_u32(out, 40, self.status);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        Ok(Self {
            h_root: rd_u32(bytes, 0),
            h_parent: rd_u32(bytes, 4),
            h_new: rd_u32(bytes, 8),
            class: rd_u32(bytes, 12),
            params: rd_u64(bytes, 16),
            rights: rd_u64(bytes, 24),
            params_size: rd_u32(bytes, 32),
            flags: rd_u32(bytes, 36),
            status: rd_u32(bytes, 40),
            _pad: rd_u32(bytes, 44),
        })
    }
}

/// `NVOS21_PARAMETERS` (32 B, [`core/nv-core/src/rmapi/node.rs:349`](../../../../core/nv-core/src/rmapi/node.rs#L349),
/// [docs/RM-UAPI.md](../../../../docs/RM-UAPI.md) §2.2 escape `0x2b` compact form).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct RmAlloc21 {
    pub h_root: u32,
    pub h_parent: u32,
    pub h_new: u32,
    pub class: u32,
    pub params: u64,
    pub params_size: u32,
    pub status: u32,
}

impl WireStruct for RmAlloc21 {
    const SIZE: usize = 32;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        out.fill(0);
        wr_u32(out, 0, self.h_root);
        wr_u32(out, 4, self.h_parent);
        wr_u32(out, 8, self.h_new);
        wr_u32(out, 12, self.class);
        wr_u64(out, 16, self.params);
        wr_u32(out, 24, self.params_size);
        wr_u32(out, 28, self.status);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        Ok(Self {
            h_root: rd_u32(bytes, 0),
            h_parent: rd_u32(bytes, 4),
            h_new: rd_u32(bytes, 8),
            class: rd_u32(bytes, 12),
            params: rd_u64(bytes, 16),
            params_size: rd_u32(bytes, 24),
            status: rd_u32(bytes, 28),
        })
    }
}

/// `NVOS05_PARAMETERS` (20 B, `docs/RM-UAPI.md` §2.2 escape `0x28` parameterless object alloc).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct RmAllocObject {
    pub h_root: u32,
    pub h_parent: u32,
    pub h_new: u32,
    pub class: u32,
    pub status: u32,
}

impl WireStruct for RmAllocObject {
    const SIZE: usize = 20;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        wr_u32(out, 0, self.h_root);
        wr_u32(out, 4, self.h_parent);
        wr_u32(out, 8, self.h_new);
        wr_u32(out, 12, self.class);
        wr_u32(out, 16, self.status);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        Ok(Self {
            h_root: rd_u32(bytes, 0),
            h_parent: rd_u32(bytes, 4),
            h_new: rd_u32(bytes, 8),
            class: rd_u32(bytes, 12),
            status: rd_u32(bytes, 16),
        })
    }
}

/// `NVOS00_PARAMETERS` (`RmFree`, 16 B, `core/nv-core-abi/src/lib.rs:575-581`).
/// Used by `NvdSelector::RmFree` (selector 3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct RmFree {
    pub h_root: u32,
    pub h_parent: u32,
    pub h_object: u32,
    pub status: u32,
}

impl WireStruct for RmFree {
    const SIZE: usize = 16;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        wr_u32(out, 0, self.h_root);
        wr_u32(out, 4, self.h_parent);
        wr_u32(out, 8, self.h_object);
        wr_u32(out, 12, self.status);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        Ok(Self {
            h_root: rd_u32(bytes, 0),
            h_parent: rd_u32(bytes, 4),
            h_object: rd_u32(bytes, 8),
            status: rd_u32(bytes, 12),
        })
    }
}

/// `NVOS54_PARAMETERS` (`RmControl`, 32 B, `core/nv-core-abi/src/lib.rs:477-486`).
/// Used by `NvdSelector::RmControl` (selector 4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct RmControl {
    pub h_client: u32,
    pub h_object: u32,
    pub cmd: u32,
    pub flags: u32,
    pub params: u64,
    pub params_size: u32,
    pub status: u32,
}

impl WireStruct for RmControl {
    const SIZE: usize = 32;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        wr_u32(out, 0, self.h_client);
        wr_u32(out, 4, self.h_object);
        wr_u32(out, 8, self.cmd);
        wr_u32(out, 12, self.flags);
        wr_u64(out, 16, self.params);
        wr_u32(out, 24, self.params_size);
        wr_u32(out, 28, self.status);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        Ok(Self {
            h_client: rd_u32(bytes, 0),
            h_object: rd_u32(bytes, 4),
            cmd: rd_u32(bytes, 8),
            flags: rd_u32(bytes, 12),
            params: rd_u64(bytes, 16),
            params_size: rd_u32(bytes, 24),
            status: rd_u32(bytes, 28),
        })
    }
}

/// `NVOS33_PARAMETERS` + `fd` (`RmMapMemory`, 56 B, `core/nv-core/src/rmapi/node.rs:1170-1175`,
/// `docs/RM-UAPI.md` §2.2 escape `0x4e`, §4 selector 5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct RmMapMemory {
    pub h_client: u32,
    pub h_device: u32,
    pub h_memory: u32,
    pub _pad0: u32,
    pub offset: u64,
    pub length: u64,
    pub p_linear_address: u64,
    pub status: u32,
    pub flags: u32,
    pub fd: i32,
    pub _pad1: u32,
}

impl WireStruct for RmMapMemory {
    const SIZE: usize = 56;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        out.fill(0);
        wr_u32(out, 0, self.h_client);
        wr_u32(out, 4, self.h_device);
        wr_u32(out, 8, self.h_memory);
        wr_u64(out, 16, self.offset);
        wr_u64(out, 24, self.length);
        wr_u64(out, 32, self.p_linear_address);
        wr_u32(out, 40, self.status);
        wr_u32(out, 44, self.flags);
        wr_i32(out, 48, self.fd);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        Ok(Self {
            h_client: rd_u32(bytes, 0),
            h_device: rd_u32(bytes, 4),
            h_memory: rd_u32(bytes, 8),
            _pad0: rd_u32(bytes, 12),
            offset: rd_u64(bytes, 16),
            length: rd_u64(bytes, 24),
            p_linear_address: rd_u64(bytes, 32),
            status: rd_u32(bytes, 40),
            flags: rd_u32(bytes, 44),
            fd: rd_i32(bytes, 48),
            _pad1: rd_u32(bytes, 52),
        })
    }
}

/// `NVOS34_PARAMETERS` (`RmUnmapMemory`, 32 B, `core/nv-core/src/rmapi/node.rs:1500-1501`,
/// `docs/RM-UAPI.md` §2.2 escape `0x4f`, §4 selector 6).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct RmUnmapMemory {
    pub h_client: u32,
    pub h_device: u32,
    pub h_memory: u32,
    pub _pad0: u32,
    pub p_linear_address: u64,
    pub status: u32,
    pub flags: u32,
}

impl WireStruct for RmUnmapMemory {
    const SIZE: usize = 32;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        out.fill(0);
        wr_u32(out, 0, self.h_client);
        wr_u32(out, 4, self.h_device);
        wr_u32(out, 8, self.h_memory);
        wr_u64(out, 16, self.p_linear_address);
        wr_u32(out, 24, self.status);
        wr_u32(out, 28, self.flags);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        Ok(Self {
            h_client: rd_u32(bytes, 0),
            h_device: rd_u32(bytes, 4),
            h_memory: rd_u32(bytes, 8),
            _pad0: rd_u32(bytes, 12),
            p_linear_address: rd_u64(bytes, 16),
            status: rd_u32(bytes, 24),
            flags: rd_u32(bytes, 28),
        })
    }
}

/// `NVOS46_PARAMETERS` (`RmMapMemoryDma`, 64 B, `core/nv-core/src/rmapi/node.rs:1573-1597`,
/// `docs/RM-UAPI.md` §2.2 escape `0x57`, §4 selector 7).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct RmMapMemoryDma {
    pub h_client: u32,
    pub h_device: u32,
    pub h_dma: u32,
    pub h_memory: u32,
    pub offset: u64,
    pub length: u64,
    pub flags: u32,
    pub flags2: u32,
    pub kind_override: u32,
    pub _pad0: u32,
    pub dma_offset: u64,
    pub status: u32,
    pub _pad1: u32,
}

impl WireStruct for RmMapMemoryDma {
    const SIZE: usize = 64;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        out.fill(0);
        wr_u32(out, 0, self.h_client);
        wr_u32(out, 4, self.h_device);
        wr_u32(out, 8, self.h_dma);
        wr_u32(out, 12, self.h_memory);
        wr_u64(out, 16, self.offset);
        wr_u64(out, 24, self.length);
        wr_u32(out, 32, self.flags);
        wr_u32(out, 36, self.flags2);
        wr_u32(out, 40, self.kind_override);
        wr_u64(out, 48, self.dma_offset);
        wr_u32(out, 56, self.status);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        Ok(Self {
            h_client: rd_u32(bytes, 0),
            h_device: rd_u32(bytes, 4),
            h_dma: rd_u32(bytes, 8),
            h_memory: rd_u32(bytes, 12),
            offset: rd_u64(bytes, 16),
            length: rd_u64(bytes, 24),
            flags: rd_u32(bytes, 32),
            flags2: rd_u32(bytes, 36),
            kind_override: rd_u32(bytes, 40),
            _pad0: rd_u32(bytes, 44),
            dma_offset: rd_u64(bytes, 48),
            status: rd_u32(bytes, 56),
            _pad1: rd_u32(bytes, 60),
        })
    }
}

/// `NVOS47_PARAMETERS` (`RmUnmapMemoryDma`, 48 B, `core/nv-core/src/rmapi/node.rs:2918-2934`,
/// `docs/RM-UAPI.md` §2.2 escape `0x58`, §4 selector 8).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct RmUnmapMemoryDma {
    pub h_client: u32,
    pub h_device: u32,
    pub h_dma: u32,
    pub h_memory: u32,
    pub flags: u32,
    pub _pad0: u32,
    pub dma_offset: u64,
    pub size: u64,
    pub status: u32,
    pub _pad1: u32,
}

impl WireStruct for RmUnmapMemoryDma {
    const SIZE: usize = 48;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        out.fill(0);
        wr_u32(out, 0, self.h_client);
        wr_u32(out, 4, self.h_device);
        wr_u32(out, 8, self.h_dma);
        wr_u32(out, 12, self.h_memory);
        wr_u32(out, 16, self.flags);
        wr_u64(out, 24, self.dma_offset);
        wr_u64(out, 32, self.size);
        wr_u32(out, 40, self.status);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        Ok(Self {
            h_client: rd_u32(bytes, 0),
            h_device: rd_u32(bytes, 4),
            h_dma: rd_u32(bytes, 8),
            h_memory: rd_u32(bytes, 12),
            flags: rd_u32(bytes, 16),
            _pad0: rd_u32(bytes, 20),
            dma_offset: rd_u64(bytes, 24),
            size: rd_u64(bytes, 32),
            status: rd_u32(bytes, 40),
            _pad1: rd_u32(bytes, 44),
        })
    }
}

/// `NVOS55_PARAMETERS` (`RmDupObject`, 28 B, `core/nv-core/src/rmapi/node.rs:1057-1062`,
/// `docs/RM-UAPI.md` §2.2 escape `0x34`, §4 selector 9).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct RmDupObject {
    pub h_client: u32,
    pub h_parent: u32,
    pub h_object: u32,
    pub h_client_src: u32,
    pub h_object_src: u32,
    pub flags: u32,
    pub status: u32,
}

impl WireStruct for RmDupObject {
    const SIZE: usize = 28;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        wr_u32(out, 0, self.h_client);
        wr_u32(out, 4, self.h_parent);
        wr_u32(out, 8, self.h_object);
        wr_u32(out, 12, self.h_client_src);
        wr_u32(out, 16, self.h_object_src);
        wr_u32(out, 20, self.flags);
        wr_u32(out, 24, self.status);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        Ok(Self {
            h_client: rd_u32(bytes, 0),
            h_parent: rd_u32(bytes, 4),
            h_object: rd_u32(bytes, 8),
            h_client_src: rd_u32(bytes, 12),
            h_object_src: rd_u32(bytes, 16),
            flags: rd_u32(bytes, 20),
            status: rd_u32(bytes, 24),
        })
    }
}

/// `RS_SHARE_POLICY` embedded inside [`RmShareObject`] (12 B, `core/nv-core/src/rmapi/node.rs:1158-1163`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct RsSharePolicy {
    pub target: u32,
    pub access_mask: u32,
    pub share_type: u16,
    pub action: u8,
    pub _pad: u8,
}

/// `NVOS57_PARAMETERS` (`RmShareObject`, 24 B, `core/nv-core/src/rmapi/node.rs:1155-1166`,
/// `docs/RM-UAPI.md` §2.2 escape `0x35`, §4 selector 10).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct RmShareObject {
    pub h_client: u32,
    pub h_object: u32,
    pub share_policy: RsSharePolicy,
    pub status: u32,
}

impl WireStruct for RmShareObject {
    const SIZE: usize = 24;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        out.fill(0);
        wr_u32(out, 0, self.h_client);
        wr_u32(out, 4, self.h_object);
        wr_u32(out, 8, self.share_policy.target);
        wr_u32(out, 12, self.share_policy.access_mask);
        wr_u16(out, 16, self.share_policy.share_type);
        out[18] = self.share_policy.action;
        wr_u32(out, 20, self.status);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        Ok(Self {
            h_client: rd_u32(bytes, 0),
            h_object: rd_u32(bytes, 4),
            share_policy: RsSharePolicy {
                target: rd_u32(bytes, 8),
                access_mask: rd_u32(bytes, 12),
                share_type: rd_u16(bytes, 16),
                action: bytes[18],
                _pad: bytes[19],
            },
            status: rd_u32(bytes, 20),
        })
    }
}

/// `nv_ioctl_alloc_os_event_t` (16 B, `core/nv-core-abi/src/lib.rs:178-184`,
/// `docs/RM-UAPI.md` §4 selector 11). On macOS, `fd` carries the assigned `osEventId`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct AllocOsEvent {
    pub h_client: u32,
    pub h_device: u32,
    pub fd: u32,
    pub status: u32,
}

impl WireStruct for AllocOsEvent {
    const SIZE: usize = 16;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        wr_u32(out, 0, self.h_client);
        wr_u32(out, 4, self.h_device);
        wr_u32(out, 8, self.fd);
        wr_u32(out, 12, self.status);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        Ok(Self {
            h_client: rd_u32(bytes, 0),
            h_device: rd_u32(bytes, 4),
            fd: rd_u32(bytes, 8),
            status: rd_u32(bytes, 12),
        })
    }
}

/// `nv_ioctl_free_os_event_t` (16 B, `core/nv-core-abi/src/lib.rs:211-217`,
/// `docs/RM-UAPI.md` §4 selector 12).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct FreeOsEvent {
    pub h_client: u32,
    pub h_device: u32,
    pub fd: u32,
    pub status: u32,
}

impl WireStruct for FreeOsEvent {
    const SIZE: usize = 16;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        wr_u32(out, 0, self.h_client);
        wr_u32(out, 4, self.h_device);
        wr_u32(out, 8, self.fd);
        wr_u32(out, 12, self.status);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        Ok(Self {
            h_client: rd_u32(bytes, 0),
            h_device: rd_u32(bytes, 4),
            fd: rd_u32(bytes, 8),
            status: rd_u32(bytes, 12),
        })
    }
}

/// `NVOS41_PARAMETERS` (`RmGetEventData`, 16 B, `docs/RM-UAPI.md` §2.2 escape `0x52`, §4 selector 13).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct RmGetEventData {
    pub p_event: u64,
    pub more_events: u32,
    pub status: u32,
}

impl WireStruct for RmGetEventData {
    const SIZE: usize = 16;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        wr_u64(out, 0, self.p_event);
        wr_u32(out, 8, self.more_events);
        wr_u32(out, 12, self.status);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        Ok(Self {
            p_event: rd_u64(bytes, 0),
            more_events: rd_u32(bytes, 8),
            status: rd_u32(bytes, 12),
        })
    }
}

// Compile-time ABI size, alignment, and field-offset assertions.
const _: () = {
    assert!(size_of::<PciInfo>() == 12);
    assert!(align_of::<PciInfo>() == 4);
    assert!(offset_of!(PciInfo, domain) == 0);
    assert!(offset_of!(PciInfo, bus) == 4);
    assert!(offset_of!(PciInfo, slot) == 5);
    assert!(offset_of!(PciInfo, function) == 6);
    assert!(offset_of!(PciInfo, vendor_id) == 8);
    assert!(offset_of!(PciInfo, device_id) == 10);

    assert!(size_of::<CardInfo>() == 72);
    assert!(align_of::<CardInfo>() == 8);
    assert!(offset_of!(CardInfo, valid) == 0);
    assert!(offset_of!(CardInfo, pci_info) == 4);
    assert!(offset_of!(CardInfo, gpu_id) == 16);
    assert!(offset_of!(CardInfo, interrupt_line) == 20);
    assert!(offset_of!(CardInfo, reg_address) == 24);
    assert!(offset_of!(CardInfo, reg_size) == 32);
    assert!(offset_of!(CardInfo, fb_address) == 40);
    assert!(offset_of!(CardInfo, fb_size) == 48);
    assert!(offset_of!(CardInfo, minor_number) == 56);
    assert!(offset_of!(CardInfo, dev_name) == 60);

    assert!(size_of::<RmApiVersion>() == 72);
    assert!(align_of::<RmApiVersion>() == 4);
    assert!(offset_of!(RmApiVersion, cmd) == 0);
    assert!(offset_of!(RmApiVersion, reply) == 4);
    assert!(offset_of!(RmApiVersion, version_string) == 8);

    assert!(size_of::<RmAlloc>() == 48);
    assert!(align_of::<RmAlloc>() == 8);
    assert!(offset_of!(RmAlloc, h_root) == 0);
    assert!(offset_of!(RmAlloc, h_parent) == 4);
    assert!(offset_of!(RmAlloc, h_new) == 8);
    assert!(offset_of!(RmAlloc, class) == 12);
    assert!(offset_of!(RmAlloc, params) == 16);
    assert!(offset_of!(RmAlloc, rights) == 24);
    assert!(offset_of!(RmAlloc, params_size) == 32);
    assert!(offset_of!(RmAlloc, flags) == 36);
    assert!(offset_of!(RmAlloc, status) == 40);

    assert!(size_of::<RmAlloc21>() == 32);
    assert!(align_of::<RmAlloc21>() == 8);
    assert!(offset_of!(RmAlloc21, params) == 16);
    assert!(offset_of!(RmAlloc21, params_size) == 24);
    assert!(offset_of!(RmAlloc21, status) == 28);

    assert!(size_of::<RmAllocObject>() == 20);
    assert!(align_of::<RmAllocObject>() == 4);
    assert!(offset_of!(RmAllocObject, status) == 16);

    assert!(size_of::<RmFree>() == 16);
    assert!(align_of::<RmFree>() == 4);
    assert!(offset_of!(RmFree, h_root) == 0);
    assert!(offset_of!(RmFree, h_parent) == 4);
    assert!(offset_of!(RmFree, h_object) == 8);
    assert!(offset_of!(RmFree, status) == 12);

    assert!(size_of::<RmControl>() == 32);
    assert!(align_of::<RmControl>() == 8);
    assert!(offset_of!(RmControl, h_client) == 0);
    assert!(offset_of!(RmControl, h_object) == 4);
    assert!(offset_of!(RmControl, cmd) == 8);
    assert!(offset_of!(RmControl, flags) == 12);
    assert!(offset_of!(RmControl, params) == 16);
    assert!(offset_of!(RmControl, params_size) == 24);
    assert!(offset_of!(RmControl, status) == 28);

    assert!(size_of::<RmMapMemory>() == 56);
    assert!(align_of::<RmMapMemory>() == 8);
    assert!(offset_of!(RmMapMemory, h_client) == 0);
    assert!(offset_of!(RmMapMemory, h_device) == 4);
    assert!(offset_of!(RmMapMemory, h_memory) == 8);
    assert!(offset_of!(RmMapMemory, offset) == 16);
    assert!(offset_of!(RmMapMemory, length) == 24);
    assert!(offset_of!(RmMapMemory, p_linear_address) == 32);
    assert!(offset_of!(RmMapMemory, status) == 40);
    assert!(offset_of!(RmMapMemory, flags) == 44);
    assert!(offset_of!(RmMapMemory, fd) == 48);

    assert!(size_of::<RmUnmapMemory>() == 32);
    assert!(align_of::<RmUnmapMemory>() == 8);
    assert!(offset_of!(RmUnmapMemory, h_client) == 0);
    assert!(offset_of!(RmUnmapMemory, h_device) == 4);
    assert!(offset_of!(RmUnmapMemory, h_memory) == 8);
    assert!(offset_of!(RmUnmapMemory, p_linear_address) == 16);
    assert!(offset_of!(RmUnmapMemory, status) == 24);
    assert!(offset_of!(RmUnmapMemory, flags) == 28);

    assert!(size_of::<RmMapMemoryDma>() == 64);
    assert!(align_of::<RmMapMemoryDma>() == 8);
    assert!(offset_of!(RmMapMemoryDma, h_client) == 0);
    assert!(offset_of!(RmMapMemoryDma, h_device) == 4);
    assert!(offset_of!(RmMapMemoryDma, h_dma) == 8);
    assert!(offset_of!(RmMapMemoryDma, h_memory) == 12);
    assert!(offset_of!(RmMapMemoryDma, offset) == 16);
    assert!(offset_of!(RmMapMemoryDma, length) == 24);
    assert!(offset_of!(RmMapMemoryDma, flags) == 32);
    assert!(offset_of!(RmMapMemoryDma, flags2) == 36);
    assert!(offset_of!(RmMapMemoryDma, kind_override) == 40);
    assert!(offset_of!(RmMapMemoryDma, dma_offset) == 48);
    assert!(offset_of!(RmMapMemoryDma, status) == 56);

    assert!(size_of::<RmUnmapMemoryDma>() == 48);
    assert!(align_of::<RmUnmapMemoryDma>() == 8);
    assert!(offset_of!(RmUnmapMemoryDma, h_client) == 0);
    assert!(offset_of!(RmUnmapMemoryDma, h_device) == 4);
    assert!(offset_of!(RmUnmapMemoryDma, h_dma) == 8);
    assert!(offset_of!(RmUnmapMemoryDma, h_memory) == 12);
    assert!(offset_of!(RmUnmapMemoryDma, flags) == 16);
    assert!(offset_of!(RmUnmapMemoryDma, dma_offset) == 24);
    assert!(offset_of!(RmUnmapMemoryDma, size) == 32);
    assert!(offset_of!(RmUnmapMemoryDma, status) == 40);

    assert!(size_of::<RmDupObject>() == 28);
    assert!(align_of::<RmDupObject>() == 4);
    assert!(offset_of!(RmDupObject, h_client) == 0);
    assert!(offset_of!(RmDupObject, h_parent) == 4);
    assert!(offset_of!(RmDupObject, h_object) == 8);
    assert!(offset_of!(RmDupObject, h_client_src) == 12);
    assert!(offset_of!(RmDupObject, h_object_src) == 16);
    assert!(offset_of!(RmDupObject, flags) == 20);
    assert!(offset_of!(RmDupObject, status) == 24);

    assert!(size_of::<RsSharePolicy>() == 12);
    assert!(size_of::<RmShareObject>() == 24);
    assert!(align_of::<RmShareObject>() == 4);
    assert!(offset_of!(RmShareObject, h_client) == 0);
    assert!(offset_of!(RmShareObject, h_object) == 4);
    assert!(offset_of!(RmShareObject, share_policy) == 8);
    assert!(offset_of!(RmShareObject, status) == 20);

    assert!(size_of::<AllocOsEvent>() == 16);
    assert!(align_of::<AllocOsEvent>() == 4);
    assert!(offset_of!(AllocOsEvent, fd) == 8);
    assert!(offset_of!(AllocOsEvent, status) == 12);

    assert!(size_of::<FreeOsEvent>() == 16);
    assert!(align_of::<FreeOsEvent>() == 4);
    assert!(offset_of!(FreeOsEvent, fd) == 8);
    assert!(offset_of!(FreeOsEvent, status) == 12);

    assert!(size_of::<RmGetEventData>() == 16);
    assert!(align_of::<RmGetEventData>() == 8);
    assert!(offset_of!(RmGetEventData, p_event) == 0);
    assert!(offset_of!(RmGetEventData, more_events) == 8);
    assert!(offset_of!(RmGetEventData, status) == 12);
};
