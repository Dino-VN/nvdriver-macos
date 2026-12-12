//! Low-level `NVDUserClient` transport trait implemented by [`crate::IokitTransport`] and
//! [`crate::MockTransport`].

use crate::error::LibRmError;
use nvd_uapi::{
    AllocOsEvent, CardInfo, FreeOsEvent, RmAlloc, RmApiVersion, RmControl, RmDupObject, RmFree,
    RmGetEventData, RmMapMemory, RmMapMemoryDma, RmMapMemoryScalars, RmShareObject,
    RmUnmapMemory, RmUnmapMemoryDma,
};

/// Result of [`RmTransport::rm_map_memory`] containing both RM scalars and the mapped VA.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MapMemoryResult {
    pub scalars: RmMapMemoryScalars,
    /// Task virtual address from `IOConnectMapMemory64` (or mock backing buffer address).
    pub virtual_address: u64,
    /// Mapped byte size returned by the VM / transport.
    pub mapped_size: u64,
}

/// Validated type-8 import arguments in kernel/kext/NVDCore/NVDQueueBridge.hpp order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueSurfaceImport([u64; 6]);

impl QueueSurfaceImport {
    pub fn new(
        client: u32,
        device: u32,
        memory: u32,
        surface_id: u32,
        bytes: u64,
        user_address: u64,
    ) -> Result<Self, LibRmError> {
        if client == 0 || device == 0 || memory == 0 || surface_id == 0 {
            return Err(LibRmError::InvalidArgument("zero IOSurface import handle or ID"));
        }
        // NVDQueueBridge.hpp: TU106 uses 4 KiB leaves, kNVDAccelMaxMapBytes = 64 MiB.
        if bytes == 0
            || bytes > (64 << 20)
            || user_address == 0
            || (bytes | user_address) & 0xfff != 0
            || user_address.checked_add(bytes).is_none()
        {
            return Err(LibRmError::InvalidArgument("invalid IOSurface import range"));
        }
        Ok(Self([
            client.into(),
            device.into(),
            memory.into(),
            surface_id.into(),
            bytes,
            user_address,
        ]))
    }

    pub fn scalars(&self) -> &[u64; 6] {
        &self.0
    }
}

/// Transport abstraction mirroring the `NVDUserClient` external method selectors (`0..14`).
pub trait RmTransport {
    /// Human-readable backend name (`"iokit"` or `"mock"`).
    fn mode_name(&self) -> &'static str;

    /// Selector `0`: `OpenClient` / `CardInfo`. Returns discovered GPUs.
    fn card_info(&mut self) -> Result<Vec<CardInfo>, LibRmError>;

    /// Selector `1`: `NegotiateVersion`.
    fn negotiate_version(&mut self, req: &mut RmApiVersion) -> Result<(), LibRmError>;

    /// Selector `2`: `RmAlloc`.
    fn rm_alloc(&mut self, req: &mut RmAlloc, params: &mut [u8]) -> Result<(), LibRmError>;

    /// Selector `3`: `RmFree`.
    fn rm_free(&mut self, req: &mut RmFree) -> Result<(), LibRmError>;

    /// Selector `4`: `RmControl`.
    fn rm_control(&mut self, req: &mut RmControl, params: &mut [u8]) -> Result<(), LibRmError>;

    /// Selector `5`: `RmMapMemory` + `IOConnectMapMemory64`.
    fn rm_map_memory(&mut self, req: &mut RmMapMemory) -> Result<MapMemoryResult, LibRmError>;

    /// Selector `6`: `IOConnectUnmapMemory64` + `RmUnmapMemory`.
    fn rm_unmap_memory(&mut self, req: &mut RmUnmapMemory) -> Result<(), LibRmError>;

    /// Selector `7`: `RmMapMemoryDma`.
    fn rm_map_memory_dma(&mut self, req: &mut RmMapMemoryDma) -> Result<(), LibRmError>;

    /// Selector `8`: `RmUnmapMemoryDma`.
    fn rm_unmap_memory_dma(&mut self, req: &mut RmUnmapMemoryDma) -> Result<(), LibRmError>;

    /// Private queue method. On success, map and free the requested RM memory handle normally.
    fn import_iosurface(&mut self, _req: QueueSurfaceImport) -> Result<(), LibRmError> {
        Err(LibRmError::Unsupported("IOSurface import requires NVDAccel2"))
    }

    /// Selector `9`: `RmDupObject`.
    fn rm_dup_object(&mut self, req: &mut RmDupObject) -> Result<(), LibRmError>;

    /// Selector `10`: `RmShareObject`.
    fn rm_share_object(&mut self, req: &mut RmShareObject) -> Result<(), LibRmError>;

    /// Selector `11`: `AllocOsEvent`.
    fn alloc_os_event(&mut self, req: &mut AllocOsEvent) -> Result<(), LibRmError>;

    /// Selector `12`: `FreeOsEvent`.
    fn free_os_event(&mut self, req: &mut FreeOsEvent) -> Result<(), LibRmError>;

    /// Selector `13`: `RmGetEventData`. Returns number of payload bytes copied.
    fn rm_get_event_data(
        &mut self,
        req: &mut RmGetEventData,
        payload: &mut [u8],
    ) -> Result<usize, LibRmError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_surface_import_scalars_and_range() {
        let address = 0x1_2345_6000;
        let max = 64 << 20;
        let req = QueueSurfaceImport::new(11, 22, 33, 44, max, address).unwrap();
        assert_eq!(req.scalars(), &[11, 22, 33, 44, max, address]);
        for (bytes, user_address) in [
            (0, address),
            (4096, 0),
            (4097, address),
            (4096, address + 1),
            (max + 4096, address),
            (4096, u64::MAX - 4095),
        ] {
            assert!(matches!(
                QueueSurfaceImport::new(11, 22, 33, 44, bytes, user_address),
                Err(LibRmError::InvalidArgument(_))
            ));
        }
    }
}
