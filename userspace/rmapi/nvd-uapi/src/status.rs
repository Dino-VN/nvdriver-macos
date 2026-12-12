//! NVIDIA RM status codes (`NV_STATUS`).
//!
//! Sources: [`core/nv-core-abi/src/lib.rs:24-43`](../../../../core/nv-core-abi/src/lib.rs#L24-L43),
//! [`core/nv-core/src/rmapi/status.rs`](../../../../core/nv-core/src/rmapi/status.rs).

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct NvStatus(pub u32);

impl NvStatus {
    pub const OK: Self = Self(0x00);
    pub const BUFFER_TOO_SMALL: Self = Self(0x02);
    pub const GPU_IS_LOST: Self = Self(0x0f);
    pub const ILLEGAL_ACTION: Self = Self(0x16);
    pub const IN_USE: Self = Self(0x17);
    pub const INSERT_DUPLICATE_NAME: Self = Self(0x19);
    pub const INSUFFICIENT_RESOURCES: Self = Self(0x1a);
    pub const INSUFFICIENT_PERMISSIONS: Self = Self(0x1b);
    pub const INVALID_ADDRESS: Self = Self(0x1e);
    pub const INVALID_ARGUMENT: Self = Self(0x1f);
    pub const INVALID_BASE: Self = Self(0x20);
    pub const INVALID_CHANNEL: Self = Self(0x21);
    pub const INVALID_CLASS: Self = Self(0x22);
    pub const INVALID_CLIENT: Self = Self(0x23);
    pub const INVALID_DATA: Self = Self(0x25);
    pub const INVALID_DEVICE: Self = Self(0x26);
    pub const INVALID_EVENT: Self = Self(0x28);
    pub const INVALID_FLAGS: Self = Self(0x29);
    pub const INVALID_LIMIT: Self = Self(0x2e);
    pub const INVALID_LOCK_STATE: Self = Self(0x2f);
    pub const INVALID_OBJECT: Self = Self(0x31);
    pub const INVALID_OBJECT_HANDLE: Self = Self(0x33);
    pub const INVALID_OBJECT_PARENT: Self = Self(0x36);
    pub const INVALID_OWNER: Self = Self(0x39);
    pub const INVALID_PARAM_STRUCT: Self = Self(0x3a);
    pub const INVALID_PARAMETER: Self = Self(0x3b);
    pub const INVALID_POINTER: Self = Self(0x3d);
    pub const INVALID_REQUEST: Self = Self(0x3f);
    pub const INVALID_STATE: Self = Self(0x40);
    pub const NO_FREE_FIFOS: Self = Self(0x4f);
    pub const NO_MEMORY: Self = Self(0x51);
    pub const NOT_READY: Self = Self(0x55);
    pub const NOT_SUPPORTED: Self = Self(0x56);
    pub const OBJECT_NOT_FOUND: Self = Self(0x57);
    pub const OUT_OF_RANGE: Self = Self(0x5b);
    pub const STATE_IN_USE: Self = Self(0x63);
    pub const TIMEOUT: Self = Self(0x65);
    pub const LIB_RM_VERSION_MISMATCH: Self = Self(0x6a);
    pub const RESOURCE_LOST: Self = Self(0x6e);
    pub const UNKNOWN_ESCAPE: Self = Self(0xffff);

    #[inline]
    pub const fn is_ok(self) -> bool {
        self.0 == 0
    }

    pub const fn name(self) -> &'static str {
        match self.0 {
            0x00 => "NV_OK",
            0x02 => "NV_ERR_BUFFER_TOO_SMALL",
            0x0f => "NV_ERR_GPU_IS_LOST",
            0x16 => "NV_ERR_ILLEGAL_ACTION",
            0x17 => "NV_ERR_IN_USE",
            0x19 => "NV_ERR_INSERT_DUPLICATE_NAME",
            0x1a => "NV_ERR_INSUFFICIENT_RESOURCES",
            0x1b => "NV_ERR_INSUFFICIENT_PERMISSIONS",
            0x1e => "NV_ERR_INVALID_ADDRESS",
            0x1f => "NV_ERR_INVALID_ARGUMENT",
            0x20 => "NV_ERR_INVALID_BASE",
            0x21 => "NV_ERR_INVALID_CHANNEL",
            0x22 => "NV_ERR_INVALID_CLASS",
            0x23 => "NV_ERR_INVALID_CLIENT",
            0x25 => "NV_ERR_INVALID_DATA",
            0x26 => "NV_ERR_INVALID_DEVICE",
            0x28 => "NV_ERR_INVALID_EVENT",
            0x29 => "NV_ERR_INVALID_FLAGS",
            0x2e => "NV_ERR_INVALID_LIMIT",
            0x2f => "NV_ERR_INVALID_LOCK_STATE",
            0x31 => "NV_ERR_INVALID_OBJECT",
            0x33 => "NV_ERR_INVALID_OBJECT_HANDLE",
            0x36 => "NV_ERR_INVALID_OBJECT_PARENT",
            0x39 => "NV_ERR_INVALID_OWNER",
            0x3a => "NV_ERR_INVALID_PARAM_STRUCT",
            0x3b => "NV_ERR_INVALID_PARAMETER",
            0x3d => "NV_ERR_INVALID_POINTER",
            0x3f => "NV_ERR_INVALID_REQUEST",
            0x40 => "NV_ERR_INVALID_STATE",
            0x4f => "NV_ERR_NO_FREE_FIFOS",
            0x51 => "NV_ERR_NO_MEMORY",
            0x55 => "NV_ERR_NOT_READY",
            0x56 => "NV_ERR_NOT_SUPPORTED",
            0x57 => "NV_ERR_OBJECT_NOT_FOUND",
            0x5b => "NV_ERR_OUT_OF_RANGE",
            0x63 => "NV_ERR_STATE_IN_USE",
            0x65 => "NV_ERR_TIMEOUT",
            0x6a => "NV_ERR_LIB_RM_VERSION_MISMATCH",
            0x6e => "NV_ERR_RESOURCE_LOST",
            0xffff => "NV_ERR_UNKNOWN_ESCAPE",
            _ => "NV_ERR_UNKNOWN",
        }
    }
}

impl core::fmt::Display for NvStatus {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{} (0x{:x})", self.name(), self.0)
    }
}
