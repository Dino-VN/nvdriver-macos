use alloc::boxed::Box;
use nv_core::dma::{Backing, Constraints, Handle, Manager, SystemMemoryBackend};
use nv_core::gpu::{ga10x_gsp::GSP_PAGE, gsp_boot::PageRun};
use nv_core_abi::NvStatus;

use crate::allocator::try_box;

// Keep Manager::new's stack frame bounded on XNU's 16 KiB kernel stack.
// Boot uses 11 slots. Engine DMA is owned separately by Session::engine_regions.
const COHERENT_SLOTS: usize = 24;
pub(crate) const IMAGE_CHUNK_BYTES: u64 = 2 << 20;
pub(crate) const DMA_BITS: u8 = 40;

pub(crate) trait ScatterMemory {
    fn write(&self, offset: u64, source: &[u8]) -> Result<(), NvStatus>;
    fn segment(&self, offset: u64) -> Result<PageRun, NvStatus>;
    fn quarantine(&self);
}

pub(crate) trait BootDma: SystemMemoryBackend {
    type Scatter: ScatterMemory;

    fn allocate_scatter(&self, bytes: u64) -> Result<Self::Scatter, NvStatus>;
    /// Return zeroed, prepared memory with a single contiguous device segment.
    fn allocate_contiguous(&self, bytes: u64) -> Result<Self::Scatter, NvStatus>;
    fn read_shared(&self, backing: &Backing, offset: u64, out: &mut [u8]) -> Result<(), NvStatus>;
    fn write_shared(&self, backing: &Backing, offset: u64, source: &[u8]) -> Result<(), NvStatus>;
    fn load_word(&self, backing: &Backing, offset: u64) -> Result<u32, NvStatus>;
    fn store_word(&self, backing: &Backing, offset: u64, value: u32) -> Result<(), NvStatus>;
    fn fence(&self);
    fn quarantine(&self);
}

#[derive(Clone, Copy)]
pub(crate) struct Region {
    handle: Handle,
    pub address: u64,
}

pub(crate) struct DmaPool<B: BootDma> {
    manager: Box<Manager<B, COHERENT_SLOTS>>,
}

impl<B: BootDma> DmaPool<B> {
    #[inline(never)]
    pub fn new(backend: B) -> Result<Self, NvStatus> {
        let constraints = Constraints {
            dma_bits: DMA_BITS,
            max_segment_bytes: IMAGE_CHUNK_BYTES,
            segment_boundary_mask: u64::MAX,
        };
        let manager =
            Manager::new(backend, constraints).map_err(|_| NvStatus::INSUFFICIENT_RESOURCES)?;
        let manager = try_box(manager).ok_or(NvStatus::INSUFFICIENT_RESOURCES)?;
        Ok(Self { manager })
    }

    pub fn allocate(&mut self, bytes: u64) -> Result<Region, NvStatus> {
        let bytes = bytes
            .checked_next_multiple_of(GSP_PAGE)
            .ok_or(NvStatus::INVALID_ARGUMENT)?;
        let handle = self
            .manager
            .allocate(bytes, GSP_PAGE)
            .map_err(|_| NvStatus::INSUFFICIENT_RESOURCES)?;
        let address = self
            .manager
            .info(handle)
            .ok()
            .and_then(|info| info.mapping)
            .ok_or(NvStatus::INVALID_STATE)?
            .address;
        Ok(Region { handle, address })
    }

    pub fn write(&mut self, region: Region, offset: u64, bytes: &[u8]) -> Result<(), NvStatus> {
        self.manager
            .write_cpu(region.handle, offset, bytes)
            .map_err(|_| NvStatus::INVALID_STATE)
    }

    pub fn stage(&mut self, bytes: &[u8]) -> Result<Region, NvStatus> {
        let region = self.allocate(bytes.len() as u64)?;
        self.write(region, 0, bytes)?;
        Ok(region)
    }

    pub fn backend(&self) -> &B {
        self.manager.backend()
    }

    fn backing(&self, region: Region) -> Result<Backing, NvStatus> {
        self.manager
            .info(region.handle)
            .map(|info| info.backing)
            .map_err(|_| NvStatus::INVALID_STATE)
    }

    // These accesses follow the command/message queue ownership protocol.
    // A command slot belongs to the CPU until its write index is published.
    pub fn read_shared(
        &self,
        region: Region,
        offset: u64,
        bytes: &mut [u8],
    ) -> Result<(), NvStatus> {
        self.backend()
            .read_shared(&self.backing(region)?, offset, bytes)
    }

    pub fn write_shared(&self, region: Region, offset: u64, bytes: &[u8]) -> Result<(), NvStatus> {
        self.backend()
            .write_shared(&self.backing(region)?, offset, bytes)
    }

    pub fn load_word(&self, region: Region, offset: u64) -> Result<u32, NvStatus> {
        self.backend().load_word(&self.backing(region)?, offset)
    }

    pub fn store_word(&self, region: Region, offset: u64, value: u32) -> Result<(), NvStatus> {
        self.backend()
            .store_word(&self.backing(region)?, offset, value)
    }

    pub fn release(&mut self) -> Result<(), NvStatus> {
        self.manager
            .release_all()
            .map_err(|_| NvStatus::INVALID_STATE)
    }
}

#[cfg(not(test))]
mod xnu {
    use alloc::vec::Vec;
    use nv_core::dma::{Backend, BackendError, CpuAccess, CpuAccessBackend, DeviceMapping};

    use super::*;
    use crate::display::{DisplayBuffer, DisplayDma};
    use crate::ffi::{self, Device, DmaMemory};

    const BAD_BACKING: BackendError = BackendError(-1);

    pub(crate) struct XnuDma {
        device: Device,
        allocations: Vec<(Backing, DmaMemory)>,
        next_token: u64,
    }

    impl XnuDma {
        pub fn new(device: Device) -> Self {
            Self {
                device,
                allocations: Vec::new(),
                next_token: 1,
            }
        }

        fn lookup(&self, backing: &Backing) -> Result<&DmaMemory, BackendError> {
            self.allocations
                .iter()
                .find_map(|(key, memory)| (key == backing).then_some(memory))
                .ok_or(BAD_BACKING)
        }

        fn validate(
            &self,
            backing: &Backing,
            mapping: &DeviceMapping,
            offset: u64,
            bytes: u64,
        ) -> Result<(), BackendError> {
            let memory = self.lookup(backing)?;
            if mapping.token != backing.token
                || mapping.address != memory.iova()
                || mapping.bytes != backing.bytes
                || offset
                    .checked_add(bytes)
                    .is_none_or(|end| end > backing.bytes)
            {
                return Err(BAD_BACKING);
            }
            Ok(())
        }
    }

    impl Backend for XnuDma {
        fn allocate(&mut self, bytes: u64, alignment: u64) -> Result<Backing, BackendError> {
            self.allocations
                .try_reserve(1)
                .map_err(|_| BackendError(-2))?;
            let token = self.next_token;
            let next_token = token.checked_add(1).ok_or(BackendError(-2))?;
            let memory = self
                .device
                .allocate_dma(bytes, alignment, false)
                .map_err(|_| BackendError(-2))?;
            let backing = Backing {
                token,
                cpu_token: memory.cpu_token(),
                bytes,
                alignment,
                coherent: true,
            };
            self.allocations.push((backing, memory));
            self.next_token = next_token;
            Ok(backing)
        }

        fn map(&mut self, backing: &Backing) -> Result<DeviceMapping, BackendError> {
            Ok(DeviceMapping {
                token: backing.token,
                address: self.lookup(backing)?.iova(),
                bytes: backing.bytes,
            })
        }

        fn sync_for_device(
            &mut self,
            backing: &Backing,
            mapping: &DeviceMapping,
            offset: u64,
            bytes: u64,
        ) -> Result<(), BackendError> {
            self.validate(backing, mapping, offset, bytes)?;
            ffi::io_fence();
            Ok(())
        }

        fn sync_for_cpu(
            &mut self,
            backing: &Backing,
            mapping: &DeviceMapping,
            offset: u64,
            bytes: u64,
        ) -> Result<(), BackendError> {
            self.sync_for_device(backing, mapping, offset, bytes)
        }

        fn unmap(
            &mut self,
            backing: &Backing,
            mapping: &DeviceMapping,
        ) -> Result<(), BackendError> {
            // Coherent mappings remain prepared up to release.
            self.validate(backing, mapping, 0, 0)
        }

        fn release(&mut self, backing: &Backing) -> Result<(), BackendError> {
            let index = self
                .allocations
                .iter()
                .position(|(key, _)| key == backing)
                .ok_or(BAD_BACKING)?;
            self.allocations.swap_remove(index);
            Ok(())
        }
    }

    impl CpuAccessBackend for XnuDma {
        fn read_cpu(
            &mut self,
            access: CpuAccess<'_>,
            offset: u64,
            out: &mut [u8],
        ) -> Result<(), BackendError> {
            self.read_shared(access.backing(), offset, out)
                .map_err(|_| BAD_BACKING)
        }

        fn write_cpu(
            &mut self,
            access: CpuAccess<'_>,
            offset: u64,
            source: &[u8],
        ) -> Result<(), BackendError> {
            self.write_shared(access.backing(), offset, source)
                .map_err(|_| BAD_BACKING)
        }
    }

    impl SystemMemoryBackend for XnuDma {
        fn flush_system_memory(&mut self, access: CpuAccess<'_>) -> Result<(), BackendError> {
            self.lookup(access.backing())?;
            self.fence();
            Ok(())
        }
    }

    impl BootDma for XnuDma {
        type Scatter = DmaMemory;

        fn allocate_scatter(&self, bytes: u64) -> Result<Self::Scatter, NvStatus> {
            self.device.allocate_dma(bytes, GSP_PAGE, true)
        }

        fn allocate_contiguous(&self, bytes: u64) -> Result<DmaMemory, NvStatus> {
            // NVDXnuHal.cpp::nvd_xnu_dma_alloc checks the full segment and zeroes it.
            self.device.allocate_dma(bytes, GSP_PAGE, false)
        }

        fn read_shared(
            &self,
            backing: &Backing,
            offset: u64,
            out: &mut [u8],
        ) -> Result<(), NvStatus> {
            self.lookup(backing)
                .map_err(|_| NvStatus::INVALID_STATE)?
                .read(offset, out)
        }

        fn write_shared(
            &self,
            backing: &Backing,
            offset: u64,
            source: &[u8],
        ) -> Result<(), NvStatus> {
            self.lookup(backing)
                .map_err(|_| NvStatus::INVALID_STATE)?
                .write(offset, source)
        }

        fn load_word(&self, backing: &Backing, offset: u64) -> Result<u32, NvStatus> {
            self.lookup(backing)
                .map_err(|_| NvStatus::INVALID_STATE)?
                .read32(offset)
        }

        fn store_word(&self, backing: &Backing, offset: u64, value: u32) -> Result<(), NvStatus> {
            self.lookup(backing)
                .map_err(|_| NvStatus::INVALID_STATE)?
                .write32(offset, value)
        }

        fn fence(&self) {
            ffi::io_fence();
        }

        fn quarantine(&self) {
            for (_, memory) in &self.allocations {
                memory.quarantine();
            }
        }
    }

    impl DisplayDma for XnuDma {
        type Buffer = DmaMemory;

        fn allocate_display(&self, bytes: u64, alignment: u64) -> Result<DmaMemory, NvStatus> {
            // Scanout's contiguous backing can exceed the boot pool's image
            // chunk size. It shares the same XNU mapper and DMA lifetime rules.
            self.device.allocate_dma(bytes, alignment, false)
        }
    }

    impl DisplayBuffer for DmaMemory {
        fn address(&self) -> u64 {
            self.iova()
        }

        fn physical_address(&self) -> Result<u64, NvStatus> {
            self.physical_address()
        }
    }

    impl ScatterMemory for DmaMemory {
        fn write(&self, offset: u64, source: &[u8]) -> Result<(), NvStatus> {
            self.write(offset, source)
        }

        fn segment(&self, offset: u64) -> Result<PageRun, NvStatus> {
            self.segment(offset)
        }

        fn quarantine(&self) {
            self.quarantine();
        }
    }
}

#[cfg(not(test))]
pub(crate) use xnu::XnuDma;
