//! `NVDUserClient` (`IOUserClient`) external method selectors, notification port types,
//! and `clientMemoryForType` cookie encoding.
//!
//! Source: [docs/RM-UAPI.md](../../../../docs/RM-UAPI.md) §§3-4.

/// Maximum inline structure size accepted directly by XNU `IOConnectCallMethod` (`kIOUserClientMaxStructSize`).
/// Larger parameter blocks (`params` > 4 KiB, e.g., `0x2080_a613` at 16,916 B) pass their
/// user virtual address in the fixed RM header (`RmControl::params` / `RmAlloc::params`) so
/// `NVDUserClient` maps them via `IOMemoryDescriptor::withAddressRange(..., fOwningTask)`.
pub const IOKIT_MAX_INLINE_STRUCT: usize = 4096;

/// `IOUserClient` external method selector table for `NVDUserClient` (`docs/RM-UAPI.md` §4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum NvdSelector {
    /// Returns `CardInfo[N]` (72 B per GPU). Replaces Linux `0xc8` + `0xda`.
    OpenClient = 0,
    /// Negotiates driver version (`RmApiVersion`, 72 B). Maps to Linux `0xd2`.
    NegotiateVersion = 1,
    /// Allocates an RM object (`RmAlloc` / `NVOS64`, 48 B + optional params). Maps to `0x2b` / `0x28`.
    RmAlloc = 2,
    /// Frees an RM object (`RmFree` / `NVOS00`, 16 B). Maps to `0x29`.
    RmFree = 3,
    /// Issues an RM control call (`RmControl` / `NVOS54`, 32 B + params). Maps to `0x2a`.
    RmControl = 4,
    /// Arms a CPU mapping (`RmMapMemory` / `NVOS33`, 56 B -> 4 output scalars + `RmMapMemory`). Maps to `0x4e`.
    RmMapMemory = 5,
    /// Unmaps a CPU mapping (`RmUnmapMemory` / `NVOS34`, 32 B). Maps to `0x4f`.
    RmUnmapMemory = 6,
    /// Maps physical `hMemory` into a GPU VASpace / `hDma` (`RmMapMemoryDma` / `NVOS46`, 64 B). Maps to `0x57`.
    RmMapMemoryDma = 7,
    /// Unmaps a GPU VA range (`RmUnmapMemoryDma` / `NVOS47`, 48 B). Maps to `0x58`.
    RmUnmapMemoryDma = 8,
    /// Duplicates / imports an RM object across clients (`RmDupObject` / `NVOS55`, 28 B). Maps to `0x34`.
    RmDupObject = 9,
    /// Sets share policy for cross-client dup (`RmShareObject` / `NVOS57`, 24 B). Maps to `0x35`.
    RmShareObject = 10,
    /// Allocates an OS event slot (`AllocOsEvent`, 16 B). Maps to `0xce`.
    AllocOsEvent = 11,
    /// Frees an OS event slot (`FreeOsEvent`, 16 B). Maps to `0xcf`.
    FreeOsEvent = 12,
    /// Drains queued OS event payload (`RmGetEventData` / `NVOS41`, 16 B). Maps to `0x52`.
    RmGetEventData = 13,
    /// Privileged M1 helper staging GSP firmware chunk (`StageFirmware`).
    StageFirmware = 14,
}

impl NvdSelector {
    /// Total number of `NVDUserClient` external methods (`0..15`).
    pub const COUNT: u32 = 15;

    #[inline]
    pub const fn as_u32(self) -> u32 {
        self as u32
    }
}

/// NVDAccel2 queue client extension selector base (NVDQueueBridge.hpp).
pub const NVD_QUEUE_RM_BASE: u32 = 0x100;
/// Only OpenClient through RmUnmapMemoryDma are forwarded by the queue.
pub const NVD_QUEUE_RM_COUNT: u32 = 9;
/// Private type-8 scalar method (kernel/kext/NVDCore/NVDQueueBridge.hpp).
/// This is distinct from the ordinary NVDCore selector 9 (RmDupObject).
pub const NVD_QUEUE_IMPORT_IOSURFACE: u32 = 0x109;

impl TryFrom<u32> for NvdSelector {
    type Error = u32;

    #[inline]
    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::OpenClient),
            1 => Ok(Self::NegotiateVersion),
            2 => Ok(Self::RmAlloc),
            3 => Ok(Self::RmFree),
            4 => Ok(Self::RmControl),
            5 => Ok(Self::RmMapMemory),
            6 => Ok(Self::RmUnmapMemory),
            7 => Ok(Self::RmMapMemoryDma),
            8 => Ok(Self::RmUnmapMemoryDma),
            9 => Ok(Self::RmDupObject),
            10 => Ok(Self::RmShareObject),
            11 => Ok(Self::AllocOsEvent),
            12 => Ok(Self::FreeOsEvent),
            13 => Ok(Self::RmGetEventData),
            14 => Ok(Self::StageFirmware),
            other => Err(other),
        }
    }
}

/// Notification port type passed to `IOConnectSetNotificationPort` (`docs/RM-UAPI.md` §3.2).
pub const NVD_NOTIFY_TYPE_EVENT: u32 = 0;

/// Special `clientMemoryForType` type cookie for mapping the shared `IODataQueue` event ring
/// (`docs/RM-UAPI.md` §3.2, §4 selector 13).
pub const NVD_MEM_TYPE_EVENT_QUEUE: u32 = 0x8000_0001;

/// Highest dynamic per-client `RmMapMemory` cookie value (`1..=0x7fff_ffff`).
pub const NVD_MEM_COOKIE_MAX: u32 = 0x7fff_ffff;

/// Cache mode bits returned inside scalar output `outFlags` (`selector 5` `RmMapMemory` reply)
/// and mirrored to IOKit `clientMemoryForType` options (`docs/RM-UAPI.md` §3.1).
pub mod map_out_flags {
    /// Bits `0..=1`: cache attribute.
    pub const CACHE_MASK: u32 = 0x3;
    pub const CACHE_DEFAULT: u32 = 0;
    pub const CACHE_WRITECOMBINE: u32 = 1;
    pub const CACHE_INHIBIT: u32 = 2;
    /// Bit `2`: read-only mapping (`kIOMapReadOnly`, e.g., RUSD `0xde` or master `0x90e6`).
    pub const READ_ONLY: u32 = 1 << 2;
    /// Bit `3`: BAR1 VRAM aperture mapping.
    pub const APERTURE_VRAM: u32 = 1 << 3;
    /// Bit `4`: BAR0 register / doorbell mapping (`0xc461`, `0xc46f` USERD).
    pub const APERTURE_REG: u32 = 1 << 4;
}

/// Typed representation of a `clientMemoryForType(UInt32 type, ...)` cookie (`docs/RM-UAPI.md` §3.1-3.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NvdMemoryCookie {
    /// Dynamic map slot armed by `NvdSelector::RmMapMemory` (`1..=0x7fff_ffff`).
    MapSlot(u32),
    /// Shared `IODataQueue` ring for `RmGetEventData` / async event delivery (`0x8000_0001`).
    EventQueue,
}

impl NvdMemoryCookie {
    #[inline]
    pub const fn to_raw(self) -> u32 {
        match self {
            Self::MapSlot(slot) => slot,
            Self::EventQueue => NVD_MEM_TYPE_EVENT_QUEUE,
        }
    }

    #[inline]
    pub const fn from_raw(raw: u32) -> Option<Self> {
        if raw == NVD_MEM_TYPE_EVENT_QUEUE {
            Some(Self::EventQueue)
        } else if raw >= 1 && raw <= NVD_MEM_COOKIE_MAX {
            Some(Self::MapSlot(raw))
        } else {
            None
        }
    }
}

/// Scalar output layout returned by `NvdSelector::RmMapMemory` (`docs/RM-UAPI.md` §4 selector 5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RmMapMemoryScalars {
    /// Cookie to pass as `type` to `IOConnectMapMemory64`.
    pub map_cookie: u64,
    /// Kernel-assigned address key to pass back to `RmUnmapMemory`.
    pub out_address_key: u64,
    /// Actual byte length of the armed mapping.
    pub actual_len: u64,
    /// Cache/read-only flags (see [`map_out_flags`]).
    pub out_flags: u64,
}

impl RmMapMemoryScalars {
    #[inline]
    pub const fn to_array(self) -> [u64; 4] {
        [
            self.map_cookie,
            self.out_address_key,
            self.actual_len,
            self.out_flags,
        ]
    }

    #[inline]
    pub const fn from_array(vals: [u64; 4]) -> Self {
        Self {
            map_cookie: vals[0],
            out_address_key: vals[1],
            actual_len: vals[2],
            out_flags: vals[3],
        }
    }
}
