//! NVIDIA RM class IDs and `NV*_ALLOC_PARAMETERS` structs (R580 ABI).
//!
//! Sources: [`core/nv-core/src/rmapi/gpu.rs`](../../../../core/nv-core/src/rmapi/gpu.rs),
//! [`memory.rs`](../../../../core/nv-core/src/rmapi/memory.rs),
//! [`vaspace.rs`](../../../../core/nv-core/src/rmapi/vaspace.rs),
//! [`channel.rs`](../../../../core/nv-core/src/rmapi/channel.rs),
//! [`event.rs`](../../../../core/nv-core/src/rmapi/event.rs), and
//! [`r620_translate.rs`](../../../../core/nv-core/src/rmapi/r620_translate.rs).

use crate::wire::{check_len, rd_u32, rd_u64, wr_u32, wr_u64, WireError, WireStruct};
use core::mem::{align_of, offset_of, size_of};

/// Root & Device Hierarchy Classes
pub const CLASS_ROOT_CLIENT: u32 = 0x0041; // NV01_ROOT_CLIENT
pub const CLASS_DEVICE: u32 = 0x0080; // NV01_DEVICE_0
pub const CLASS_SUBDEVICE: u32 = 0x2080; // NV20_SUBDEVICE_0
pub const CLASS_BINARY_API: u32 = 0x2081; // NV2081_BINAPI

/// Address Space & Memory Classes
pub const CLASS_VASPACE_FERMI: u32 = 0x90f1; // FERMI_VASPACE_A
pub const CLASS_MEMORY_SYSTEM: u32 = 0x003e; // NV01_MEMORY_SYSTEM
pub const CLASS_MEMORY_LOCAL_PRIVILEGED: u32 = 0x003f; // NV01_MEMORY_LOCAL_PRIVILEGED
pub const CLASS_MEMORY_LOCAL_USER: u32 = 0x0040; // NV01_MEMORY_LOCAL_USER (VRAM)
pub const CLASS_MEMORY_VIRTUAL_NV50: u32 = 0x50a0; // NV50_MEMORY_VIRTUAL
pub const CLASS_MEMORY_VIRTUAL: u32 = 0x0070; // NV01_MEMORY_VIRTUAL
pub const CLASS_MEMORY_OS_DESCRIPTOR: u32 = 0x0071; // NV01_MEMORY_SYSTEM_OS_DESCRIPTOR
pub const CLASS_USER_SHARED_DATA: u32 = 0x00de; // RM_USER_SHARED_DATA
pub const CLASS_SUBDEVICE_MASTER: u32 = 0x90e6; // GF100_SUBDEVICE_MASTER

/// Event Classes
pub const CLASS_EVENT: u32 = 0x0005; // NV01_EVENT
pub const CLASS_EVENT_OS_EVENT: u32 = 0x0079; // NV01_EVENT_OS_EVENT

/// Channel, Usermode, and Engine Classes (TU106 Turing defaults from `gpu/chip_arch.rs`)
pub const CLASS_KEPLER_CHANNEL_GROUP_A: u32 = 0xa06c;
pub const CLASS_FERMI_CONTEXT_SHARE_A: u32 = 0x9067;
pub const CLASS_TURING_USERMODE_A: u32 = 0xc461;
pub const CLASS_TURING_CHANNEL_GPFIFO_A: u32 = 0xc46f;
pub const CLASS_TURING_A: u32 = 0xc597;
pub const CLASS_TURING_DMA_COPY_A: u32 = 0xc5b5;
pub const CLASS_TURING_COMPUTE_A: u32 = 0xc5c0;

/// Memory allocation flags (`core/nv-core/src/rmapi/memory.rs:78-96`).
pub mod mem_flags {
    pub const ALLOC_VIRTUAL: u32 = 1 << 19; // 0x0008_0000
    pub const ALLOC_SPARSE: u32 = 1 << 26; // 0x0400_0000
    pub const ALLOC_LAZY: u32 = 1 << 10; // 0x0000_0400
    pub const ALLOC_FIXED: u32 = 1 << 4; // 0x0000_0010
    pub const ALLOC_ALIGNMENT_HINT: u32 = 1 << 7; // 0x0000_0080
    pub const ALLOC_ALIGNMENT_FORCE: u32 = 1 << 8; // 0x0000_0100
    pub const ALLOC_MAP_NOT_REQUIRED: u32 = 1 << 15; // 0x0000_8000
    pub const ALLOC_PREFER_SYSMEM_PTES: u32 = 1 << 29; // 0x2000_0000
}

/// Memory location (`attr` bits `[26:25]`) and coherency (`attr` bits `[31:29]`).
pub mod mem_attr {
    pub const LOCATION_VIDMEM: u32 = 0 << 25;
    pub const LOCATION_PCI: u32 = 1 << 25;
    pub const PAGE_SIZE_4K: u32 = 0 << 23;
    pub const PAGE_SIZE_64K: u32 = 1 << 23;
    pub const PAGE_SIZE_2M: u32 = 2 << 23;
    pub const PHYSICALITY_CONTIGUOUS: u32 = 1 << 27;
    pub const PHYSICALITY_NONCONTIGUOUS: u32 = 2 << 27;
    pub const COHERENCY_UNCACHED: u32 = 0 << 29;
    pub const COHERENCY_CACHED: u32 = 1 << 29;
    pub const COHERENCY_WRITE_COMBINE: u32 = 2 << 29;
}

/// `NV0080_ALLOC_PARAMETERS` (56 B, [`gpu.rs:6928-6988`](../../../../core/nv-core/src/rmapi/gpu.rs#L6928-L6988),
/// [`node.rs:6588-6591`](../../../../core/nv-core/src/rmapi/node.rs#L6588-L6591)).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct Nv0080AllocParams {
    pub device_id: u32,
    pub h_client_share: u32,
    pub h_target_client: u32,
    pub h_target_device: u32,
    pub flags: u32,
    pub _pad0: u32,
    pub va_space_size: u64,
    pub va_start_internal: u64,
    pub va_limit_internal: u64,
    pub va_mode: u32,
    pub _pad1: u32,
}

impl WireStruct for Nv0080AllocParams {
    const SIZE: usize = 56;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        out.fill(0);
        wr_u32(out, 0, self.device_id);
        wr_u32(out, 4, self.h_client_share);
        wr_u32(out, 8, self.h_target_client);
        wr_u32(out, 12, self.h_target_device);
        wr_u32(out, 16, self.flags);
        wr_u64(out, 24, self.va_space_size);
        wr_u64(out, 32, self.va_start_internal);
        wr_u64(out, 40, self.va_limit_internal);
        wr_u32(out, 48, self.va_mode);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        Ok(Self {
            device_id: rd_u32(bytes, 0),
            h_client_share: rd_u32(bytes, 4),
            h_target_client: rd_u32(bytes, 8),
            h_target_device: rd_u32(bytes, 12),
            flags: rd_u32(bytes, 16),
            _pad0: rd_u32(bytes, 20),
            va_space_size: rd_u64(bytes, 24),
            va_start_internal: rd_u64(bytes, 32),
            va_limit_internal: rd_u64(bytes, 40),
            va_mode: rd_u32(bytes, 48),
            _pad1: rd_u32(bytes, 52),
        })
    }
}

/// `NV2080_ALLOC_PARAMETERS` (4 B, [`gpu.rs:7005`](../../../../core/nv-core/src/rmapi/gpu.rs#L7005)).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct Nv2080AllocParams {
    pub sub_device_id: u32,
}

impl WireStruct for Nv2080AllocParams {
    const SIZE: usize = 4;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        wr_u32(out, 0, self.sub_device_id);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        Ok(Self {
            sub_device_id: rd_u32(bytes, 0),
        })
    }
}

/// `NV_VASPACE_ALLOCATION_PARAMETERS` (56 B, [`vaspace.rs:42-44`](../../../../core/nv-core/src/rmapi/vaspace.rs#L42-L44)).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct NvVaspaceAllocParams {
    pub index: u32,
    pub flags: u32,
    pub va_size: u64,
    pub va_start_internal: u64,
    pub va_limit_internal: u64,
    pub big_page_size: u32,
    pub _pad0: u32,
    pub va_base: u64,
    pub pasid: u32,
    pub _pad1: u32,
}

impl WireStruct for NvVaspaceAllocParams {
    const SIZE: usize = 56;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        out.fill(0);
        wr_u32(out, 0, self.index);
        wr_u32(out, 4, self.flags);
        wr_u64(out, 8, self.va_size);
        wr_u64(out, 16, self.va_start_internal);
        wr_u64(out, 24, self.va_limit_internal);
        wr_u32(out, 32, self.big_page_size);
        wr_u64(out, 40, self.va_base);
        wr_u32(out, 48, self.pasid);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        Ok(Self {
            index: rd_u32(bytes, 0),
            flags: rd_u32(bytes, 4),
            va_size: rd_u64(bytes, 8),
            va_start_internal: rd_u64(bytes, 16),
            va_limit_internal: rd_u64(bytes, 24),
            big_page_size: rd_u32(bytes, 32),
            _pad0: rd_u32(bytes, 36),
            va_base: rd_u64(bytes, 40),
            pasid: rd_u32(bytes, 48),
            _pad1: rd_u32(bytes, 52),
        })
    }
}

/// `NV_MEMORY_ALLOCATION_PARAMS` (128 B, [`memory.rs:146-181`](../../../../core/nv-core/src/rmapi/memory.rs#L146-L181)).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct NvMemoryAllocParams {
    pub owner: u32,         // +0
    pub kind: u32,          // +4  (type)
    pub flags: u32,         // +8
    pub width: u32,         // +12
    pub height: u32,        // +16
    pub pitch: u32,         // +20
    pub attr: u32,          // +24
    pub attr2: u32,         // +28
    pub format: u32,        // +32
    pub compr_covg: u32,    // +36
    pub zcull_covg: u32,    // +40
    pub _pad0: u32,         // +44
    pub range_lo: u64,      // +48
    pub range_hi: u64,      // +56
    pub size: u64,          // +64
    pub alignment: u64,     // +72
    pub offset: u64,        // +80
    pub limit: u64,         // +88
    pub address: u64,       // +96
    pub ctag_offset: u32,   // +104
    pub h_va_space: u32,    // +108
    pub internal_flags: u32,// +112
    pub tag: u32,           // +116
    pub numa_node: i32,     // +120
    pub _pad1: u32,         // +124
}

impl WireStruct for NvMemoryAllocParams {
    const SIZE: usize = 128;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        out.fill(0);
        wr_u32(out, 0, self.owner);
        wr_u32(out, 4, self.kind);
        wr_u32(out, 8, self.flags);
        wr_u32(out, 12, self.width);
        wr_u32(out, 16, self.height);
        wr_u32(out, 20, self.pitch);
        wr_u32(out, 24, self.attr);
        wr_u32(out, 28, self.attr2);
        wr_u32(out, 32, self.format);
        wr_u32(out, 36, self.compr_covg);
        wr_u32(out, 40, self.zcull_covg);
        wr_u64(out, 48, self.range_lo);
        wr_u64(out, 56, self.range_hi);
        wr_u64(out, 64, self.size);
        wr_u64(out, 72, self.alignment);
        wr_u64(out, 80, self.offset);
        wr_u64(out, 88, self.limit);
        wr_u64(out, 96, self.address);
        wr_u32(out, 104, self.ctag_offset);
        wr_u32(out, 108, self.h_va_space);
        wr_u32(out, 112, self.internal_flags);
        wr_u32(out, 116, self.tag);
        wr_u32(out, 120, self.numa_node as u32);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        Ok(Self {
            owner: rd_u32(bytes, 0),
            kind: rd_u32(bytes, 4),
            flags: rd_u32(bytes, 8),
            width: rd_u32(bytes, 12),
            height: rd_u32(bytes, 16),
            pitch: rd_u32(bytes, 20),
            attr: rd_u32(bytes, 24),
            attr2: rd_u32(bytes, 28),
            format: rd_u32(bytes, 32),
            compr_covg: rd_u32(bytes, 36),
            zcull_covg: rd_u32(bytes, 40),
            _pad0: rd_u32(bytes, 44),
            range_lo: rd_u64(bytes, 48),
            range_hi: rd_u64(bytes, 56),
            size: rd_u64(bytes, 64),
            alignment: rd_u64(bytes, 72),
            offset: rd_u64(bytes, 80),
            limit: rd_u64(bytes, 88),
            address: rd_u64(bytes, 96),
            ctag_offset: rd_u32(bytes, 104),
            h_va_space: rd_u32(bytes, 108),
            internal_flags: rd_u32(bytes, 112),
            tag: rd_u32(bytes, 116),
            numa_node: rd_u32(bytes, 120) as i32,
            _pad1: rd_u32(bytes, 124),
        })
    }
}

/// `NV_CHANNEL_GROUP_ALLOCATION_PARAMETERS` (R580 = 20 B, [`channel.rs:118`](../../../../core/nv-core/src/rmapi/channel.rs#L118)).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct NvChannelGroupAllocParams {
    pub h_object_error: u32,
    pub h_object_ecc_error: u32,
    pub h_va_space: u32,
    pub engine_type: u32,
    pub _reserved: u32,
}

impl WireStruct for NvChannelGroupAllocParams {
    const SIZE: usize = 20;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        wr_u32(out, 0, self.h_object_error);
        wr_u32(out, 4, self.h_object_ecc_error);
        wr_u32(out, 8, self.h_va_space);
        wr_u32(out, 12, self.engine_type);
        wr_u32(out, 16, self._reserved);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        Ok(Self {
            h_object_error: rd_u32(bytes, 0),
            h_object_ecc_error: rd_u32(bytes, 4),
            h_va_space: rd_u32(bytes, 8),
            engine_type: rd_u32(bytes, 12),
            _reserved: rd_u32(bytes, 16),
        })
    }
}

/// `NV_CHANNEL_ALLOC_PARAMS` (R580 = 368 B, [`r620_translate.rs:94-114`](../../../../core/nv-core/src/rmapi/r620_translate.rs#L94-L114),
/// [`channel.rs:120,1785-1840`](../../../../core/nv-core/src/rmapi/channel.rs#L1785-L1840)).
/// Userspace fills offsets `0x00..0x90`; offsets `0x90..0x170` hold kernel memory descriptors / CC params.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct NvChannelAllocParams {
    pub h_object_error: u32,        // +0x00
    pub h_object_buffer: u32,       // +0x04
    pub gp_fifo_offset: u64,        // +0x08
    pub gp_fifo_entries: u32,       // +0x10
    pub flags: u32,                 // +0x14
    pub h_context_share: u32,       // +0x18
    pub h_va_space: u32,            // +0x1c
    pub h_userd_memory: [u32; 8],   // +0x20..+0x40
    pub userd_offset: [u64; 8],     // +0x40..+0x80
    pub engine_type: u32,           // +0x80
    pub cid: u32,                   // +0x84 (assigned by RM on output)
    pub sub_device_id: u32,         // +0x88
    pub h_object_ecc_error: u32,    // +0x8c
    /// Kernel-side / Confidential Compute fields (`0x90..0x170`, zeroed by userspace).
    pub kernel_tail: [u8; 224],
}

impl Default for NvChannelAllocParams {
    fn default() -> Self {
        Self {
            h_object_error: 0,
            h_object_buffer: 0,
            gp_fifo_offset: 0,
            gp_fifo_entries: 0,
            flags: 0,
            h_context_share: 0,
            h_va_space: 0,
            h_userd_memory: [0; 8],
            userd_offset: [0; 8],
            engine_type: 0,
            cid: 0,
            sub_device_id: 0,
            h_object_ecc_error: 0,
            kernel_tail: [0; 224],
        }
    }
}

impl WireStruct for NvChannelAllocParams {
    const SIZE: usize = 368;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        wr_u32(out, 0x00, self.h_object_error);
        wr_u32(out, 0x04, self.h_object_buffer);
        wr_u64(out, 0x08, self.gp_fifo_offset);
        wr_u32(out, 0x10, self.gp_fifo_entries);
        wr_u32(out, 0x14, self.flags);
        wr_u32(out, 0x18, self.h_context_share);
        wr_u32(out, 0x1c, self.h_va_space);
        for (i, &h) in self.h_userd_memory.iter().enumerate() {
            wr_u32(out, 0x20 + i * 4, h);
        }
        for (i, &off) in self.userd_offset.iter().enumerate() {
            wr_u64(out, 0x40 + i * 8, off);
        }
        wr_u32(out, 0x80, self.engine_type);
        wr_u32(out, 0x84, self.cid);
        wr_u32(out, 0x88, self.sub_device_id);
        wr_u32(out, 0x8c, self.h_object_ecc_error);
        out[0x90..0x170].copy_from_slice(&self.kernel_tail);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        let mut h_userd_memory = [0u32; 8];
        for (i, slot) in h_userd_memory.iter_mut().enumerate() {
            *slot = rd_u32(bytes, 0x20 + i * 4);
        }
        let mut userd_offset = [0u64; 8];
        for (i, slot) in userd_offset.iter_mut().enumerate() {
            *slot = rd_u64(bytes, 0x40 + i * 8);
        }
        let mut kernel_tail = [0u8; 224];
        kernel_tail.copy_from_slice(&bytes[0x90..0x170]);
        Ok(Self {
            h_object_error: rd_u32(bytes, 0x00),
            h_object_buffer: rd_u32(bytes, 0x04),
            gp_fifo_offset: rd_u64(bytes, 0x08),
            gp_fifo_entries: rd_u32(bytes, 0x10),
            flags: rd_u32(bytes, 0x14),
            h_context_share: rd_u32(bytes, 0x18),
            h_va_space: rd_u32(bytes, 0x1c),
            h_userd_memory,
            userd_offset,
            engine_type: rd_u32(bytes, 0x80),
            cid: rd_u32(bytes, 0x84),
            sub_device_id: rd_u32(bytes, 0x88),
            h_object_ecc_error: rd_u32(bytes, 0x8c),
            kernel_tail,
        })
    }
}

/// `NV0005_ALLOC_PARAMETERS` (`NV01_EVENT_OS_EVENT`, 24 B, [`event.rs:34-35`](../../../../core/nv-core/src/rmapi/event.rs#L34-L35)).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct NvEventOsEventParams {
    pub h_parent_client: u32,
    pub h_src_resource: u32,
    pub h_class: u32,
    pub notify_index: u32,
    pub data: u64,
}

impl WireStruct for NvEventOsEventParams {
    const SIZE: usize = 24;

    fn to_bytes(&self, out: &mut [u8]) -> Result<(), WireError> {
        check_len(out, Self::SIZE)?;
        wr_u32(out, 0, self.h_parent_client);
        wr_u32(out, 4, self.h_src_resource);
        wr_u32(out, 8, self.h_class);
        wr_u32(out, 12, self.notify_index);
        wr_u64(out, 16, self.data);
        Ok(())
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, Self::SIZE)?;
        Ok(Self {
            h_parent_client: rd_u32(bytes, 0),
            h_src_resource: rd_u32(bytes, 4),
            h_class: rd_u32(bytes, 8),
            notify_index: rd_u32(bytes, 12),
            data: rd_u64(bytes, 16),
        })
    }
}

const _: () = {
    assert!(size_of::<Nv0080AllocParams>() == 56);
    assert!(align_of::<Nv0080AllocParams>() == 8);
    assert!(offset_of!(Nv0080AllocParams, device_id) == 0);
    assert!(offset_of!(Nv0080AllocParams, h_client_share) == 4);
    assert!(offset_of!(Nv0080AllocParams, flags) == 16);
    assert!(offset_of!(Nv0080AllocParams, va_space_size) == 24);
    assert!(offset_of!(Nv0080AllocParams, va_mode) == 48);

    assert!(size_of::<Nv2080AllocParams>() == 4);
    assert!(offset_of!(Nv2080AllocParams, sub_device_id) == 0);

    assert!(size_of::<NvVaspaceAllocParams>() == 56);
    assert!(offset_of!(NvVaspaceAllocParams, index) == 0);
    assert!(offset_of!(NvVaspaceAllocParams, flags) == 4);
    assert!(offset_of!(NvVaspaceAllocParams, va_size) == 8);
    assert!(offset_of!(NvVaspaceAllocParams, big_page_size) == 32);
    assert!(offset_of!(NvVaspaceAllocParams, va_base) == 40);
    assert!(offset_of!(NvVaspaceAllocParams, pasid) == 48);

    assert!(size_of::<NvMemoryAllocParams>() == 128);
    assert!(align_of::<NvMemoryAllocParams>() == 8);
    assert!(offset_of!(NvMemoryAllocParams, owner) == 0);
    assert!(offset_of!(NvMemoryAllocParams, kind) == 4);
    assert!(offset_of!(NvMemoryAllocParams, flags) == 8);
    assert!(offset_of!(NvMemoryAllocParams, attr) == 24);
    assert!(offset_of!(NvMemoryAllocParams, attr2) == 28);
    assert!(offset_of!(NvMemoryAllocParams, size) == 64);
    assert!(offset_of!(NvMemoryAllocParams, alignment) == 72);
    assert!(offset_of!(NvMemoryAllocParams, offset) == 80);
    assert!(offset_of!(NvMemoryAllocParams, limit) == 88);
    assert!(offset_of!(NvMemoryAllocParams, address) == 96);
    assert!(offset_of!(NvMemoryAllocParams, h_va_space) == 108);

    assert!(size_of::<NvChannelGroupAllocParams>() == 20);
    assert!(offset_of!(NvChannelGroupAllocParams, h_va_space) == 8);

    assert!(size_of::<NvChannelAllocParams>() == 368);
    assert!(align_of::<NvChannelAllocParams>() == 8);
    assert!(offset_of!(NvChannelAllocParams, gp_fifo_offset) == 0x08);
    assert!(offset_of!(NvChannelAllocParams, h_va_space) == 0x1c);
    assert!(offset_of!(NvChannelAllocParams, h_userd_memory) == 0x20);
    assert!(offset_of!(NvChannelAllocParams, userd_offset) == 0x40);
    assert!(offset_of!(NvChannelAllocParams, engine_type) == 0x80);
    assert!(offset_of!(NvChannelAllocParams, cid) == 0x84);
    assert!(offset_of!(NvChannelAllocParams, sub_device_id) == 0x88);
    assert!(offset_of!(NvChannelAllocParams, kernel_tail) == 0x90);

    assert!(size_of::<NvEventOsEventParams>() == 24);
    assert!(offset_of!(NvEventOsEventParams, data) == 16);
};
