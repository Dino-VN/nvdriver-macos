//! Host-managed NV01_CONTEXT_DMA bindings in a registered display VRAM block.

use alloc::vec::Vec;

pub const INSTANCE_BYTES: u32 = 0x1_0000;
pub const HASH_BUCKETS: u16 = 1024;
const HASH_MASK: u16 = HASH_BUCKETS - 1;
const FIRST_DESCRIPTOR: u16 = 0x100;
const END_DESCRIPTOR: u16 = 0x800;
const CLIENT_MASK: u32 = 0x3fff;
pub const CONTEXT_DMA_CLASS: u32 = 0x0002;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Aperture {
    Vram = 1,
    CoherentSystem = 3,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DmaRange {
    /// GPU-visible physical offset in the specified aperture.
    pub base: u64,
    pub bytes: u64,
    pub aperture: Aperture,
    /// The allocator guarantees a single contiguous GPU-visible physical range.
    pub contiguous: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DescriptorError {
    NonContiguous,
    InvalidRange,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContextDma([u32; 5]);

impl ContextDma {
    /// Pitch-linear DMA. The base is 4 KiB aligned and the limit covers a
    /// whole number of 256-byte units within the allocation.
    pub fn pitch(range: DmaRange, read_only: bool) -> Result<Self, DescriptorError> {
        if !range.contiguous {
            return Err(DescriptorError::NonContiguous);
        }
        if range.base & 0xfff != 0 || range.bytes == 0 || range.bytes & 0xff != 0 {
            return Err(DescriptorError::InvalidRange);
        }
        let end = range
            .base
            .checked_add(range.bytes - 1)
            .ok_or(DescriptorError::InvalidRange)?;
        // reference/nvdriver/src/nvidia/kernel/gsp_route.rs:5680–5712,5809–5818.
        let flags = range.aperture as u32 | if read_only { 0 } else { 4 };
        Ok(Self([
            flags,
            (range.base >> 8) as u32,
            (range.base >> 40) as u32,
            (end >> 8) as u32,
            (end >> 40) as u32,
        ]))
    }

    pub fn words(&self) -> &[u32; 5] {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BindingKey {
    pub client: u32,
    pub context_dma: u32,
    pub channel: u8,
}

impl BindingKey {
    /// reference/nvdriver/src/nvidia/kernel/gsp_route.rs:5611–5621.
    pub fn hash_bucket(self) -> u16 {
        let channel = u32::from(self.channel);
        let client_low = ((self.client << 2) & 0x3fc) | (self.context_dma >> 30);
        let client_high = ((channel << 6) & 0x3c0) | ((self.client >> 8) & 0x3f);
        let ctx = (self.context_dma >> 20) ^ (self.context_dma >> 10) ^ self.context_dma;
        ((client_high ^ client_low ^ ((channel >> 4) & 7) ^ ctx) & u32::from(HASH_MASK)) as u16
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BindingLocation {
    pub hash_bucket: u16,
    pub descriptor_index: u16,
}

impl BindingLocation {
    pub fn hash_offset(self) -> u32 {
        u32::from(self.hash_bucket) * 8
    }

    pub fn descriptor_offset(self) -> u32 {
        u32::from(self.descriptor_index) * 32
    }
}

/// Writes are relative to the start of the 64 KiB display instance block.
pub trait InstMemIo {
    type Error;

    fn write_instmem(&mut self, byte_offset: u32, words: &[u32]) -> Result<(), Self::Error>;
    fn flush_instmem(&mut self) -> Result<(), Self::Error>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BindError<E> {
    InvalidKey,
    ConflictingContext,
    Full,
    OutOfMemory,
    Io(E),
    InstanceMemoryUnknown,
}

struct Binding {
    key: BindingKey,
    location: BindingLocation,
    descriptor: ContextDma,
}

/// Software ownership for an exclusive, initially zeroed 64 KiB instmem block.
pub struct InstMem {
    bindings: Vec<Binding>,
    hash_used: [u64; 16],
    descriptor_used: [u64; 32],
    next_descriptor: u16,
    healthy: bool,
}

impl Default for InstMem {
    fn default() -> Self {
        Self::new()
    }
}

impl InstMem {
    pub const fn new() -> Self {
        Self {
            bindings: Vec::new(),
            hash_used: [0; 16],
            descriptor_used: [0; 32],
            next_descriptor: FIRST_DESCRIPTOR,
            healthy: true,
        }
    }

    pub fn bind<E>(
        &mut self,
        io: &mut dyn InstMemIo<Error = E>,
        key: BindingKey,
        descriptor: ContextDma,
    ) -> Result<BindingLocation, BindError<E>> {
        if !self.healthy {
            return Err(BindError::InstanceMemoryUnknown);
        }
        if key.client == 0 || key.context_dma == 0 || key.channel > 0x7f {
            return Err(BindError::InvalidKey);
        }
        let mut shared_descriptor = None;
        for binding in &self.bindings {
            if (binding.key.client & CLIENT_MASK) != (key.client & CLIENT_MASK)
                || binding.key.context_dma != key.context_dma
            {
                continue;
            }
            if binding.key.client != key.client || binding.descriptor != descriptor {
                return Err(BindError::ConflictingContext);
            }
            if binding.key.channel == key.channel {
                return Ok(binding.location);
            }
            shared_descriptor = Some(binding.location.descriptor_index);
        }

        // The hash probes linearly with 10-bit wrap. Descriptors are 32-byte
        // slots starting at byte 0x2000. gsp_route.rs:5790–5851.
        let first_bucket = key.hash_bucket();
        let hash_bucket = (0..HASH_BUCKETS)
            .map(|probe| (first_bucket + probe) & HASH_MASK)
            .find(|&slot| !is_used(&self.hash_used, slot))
            .ok_or(BindError::Full)?;
        let descriptor_index = match shared_descriptor {
            Some(index) => index,
            None => (self.next_descriptor..END_DESCRIPTOR)
                .chain(FIRST_DESCRIPTOR..self.next_descriptor)
                .find(|&index| !is_used(&self.descriptor_used, index))
                .ok_or(BindError::Full)?,
        };
        self.bindings
            .try_reserve(1)
            .map_err(|_| BindError::OutOfMemory)?;
        let location = BindingLocation {
            hash_bucket,
            descriptor_index,
        };
        let tagged = (key.client & CLIENT_MASK)
            | (u32::from(descriptor_index) << 14)
            | (u32::from(key.channel) << 25);

        // Keep the table unavailable after a partial BAR1 write or failed flush.
        self.healthy = false;
        if shared_descriptor.is_none() {
            io.write_instmem(location.descriptor_offset(), descriptor.words())
                .map_err(BindError::Io)?;
        }
        io.write_instmem(location.hash_offset(), &[key.context_dma, tagged])
            .map_err(BindError::Io)?;
        io.flush_instmem().map_err(BindError::Io)?;

        set_used(&mut self.hash_used, hash_bucket, true);
        if shared_descriptor.is_none() {
            set_used(&mut self.descriptor_used, descriptor_index, true);
            self.next_descriptor = if descriptor_index + 1 == END_DESCRIPTOR {
                FIRST_DESCRIPTOR
            } else {
                descriptor_index + 1
            };
        }
        self.bindings.push(Binding {
            key,
            location,
            descriptor,
        });
        self.healthy = true;
        Ok(location)
    }

    /// The channel must have stopped using the context before unbinding.
    pub fn unbind<E>(
        &mut self,
        io: &mut dyn InstMemIo<Error = E>,
        key: BindingKey,
    ) -> Result<(), BindError<E>> {
        if !self.healthy {
            return Err(BindError::InstanceMemoryUnknown);
        }
        let Some(index) = self.bindings.iter().position(|item| item.key == key) else {
            return Ok(());
        };
        // gsp_route.rs:5868–5919 clears the hash pair and reclaims the descriptor
        // only when its final binding goes away.
        let location = self.bindings[index].location;
        self.healthy = false;
        io.write_instmem(location.hash_offset(), &[0, 0])
            .map_err(BindError::Io)?;
        io.flush_instmem().map_err(BindError::Io)?;
        self.bindings.swap_remove(index);
        set_used(&mut self.hash_used, location.hash_bucket, false);
        if !self
            .bindings
            .iter()
            .any(|item| item.location.descriptor_index == location.descriptor_index)
        {
            set_used(&mut self.descriptor_used, location.descriptor_index, false);
        }
        self.healthy = true;
        Ok(())
    }
}

fn is_used(bits: &[u64], index: u16) -> bool {
    bits[usize::from(index / 64)] & (1 << (index % 64)) != 0
}

fn set_used(bits: &mut [u64], index: u16, used: bool) {
    let word = &mut bits[usize::from(index / 64)];
    let bit = 1 << (index % 64);
    if used {
        *word |= bit;
    } else {
        *word &= !bit;
    }
}
