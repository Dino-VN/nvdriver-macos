// SPDX-License-Identifier: MIT
//! Kernel IOAccelTask imports. Each task owns an isolated GPU RM root while
//! any descriptor is mapped. The task pointer is an identity, never dereferenced.

use super::{CONTEXT_VA_START, PAGE, Rpc, State, USER_VA_START};
use crate::hal_dma::DMA_BITS;
use alloc::vec::Vec;
use nv_core::rmapi::server::RESOURCE_HANDLE_BASE;
use nv_core_abi::NvStatus;
use nvd_uapi::{
    CLASS_DEVICE, CLASS_SUBDEVICE, CLASS_VASPACE_FERMI, Nv0080AllocParams, NvVaspaceAllocParams,
    WireStruct,
};

// Handles are local to the new root. Imported pages have no firmware memory
// object. State::unmap additionally matches the exact VA and size.
const DEVICE: u32 = RESOURCE_HANDLE_BASE;
const SUBDEVICE: u32 = DEVICE + 1;
const SPACE: u32 = DEVICE + 2;
const IMPORT: u32 = DEVICE + 3;
type Owner = (usize, usize); // accelerator, task

pub(crate) trait Pin {
    fn segment(&self, offset: u64) -> Result<(u64, u64), NvStatus>;
    fn quarantine(&self);
}

pub(crate) fn pages(pin: &impl Pin, bytes: u64) -> Result<Vec<u64>, NvStatus> {
    let mut out = Vec::new();
    out.try_reserve_exact((bytes / PAGE) as usize)
        .map_err(|_| NvStatus::INSUFFICIENT_RESOURCES)?;
    let mut offset = 0;
    while offset < bytes {
        let (base, size) = pin.segment(offset)?;
        if base == 0
            || base % PAGE != 0
            || size == 0
            || size % PAGE != 0
            || size > bytes - offset
            || base.checked_add(size).is_none_or(|end| end > 1 << DMA_BITS)
        {
            return Err(NvStatus::INVALID_DATA);
        }
        out.extend((base..base + size).step_by(PAGE as usize));
        offset += size;
    }
    Ok(out)
}

// Same allocation order and wire parameters as rm_dispatch.rs::promote and
// userspace/metal/NVDMetal/src/nvd_rmapi_backend.c (steps 4 through 6).
fn open(state: &mut State, io: &mut impl Rpc) -> Result<u32, NvStatus> {
    let root = state.open(io)?;
    let setup = (|| {
        let mut device = [0; Nv0080AllocParams::SIZE];
        Nv0080AllocParams {
            h_client_share: root,
            ..Default::default()
        }
        .to_bytes(&mut device)
        .map_err(|_| NvStatus::INVALID_DATA)?;
        state.allocate(io, root, root, DEVICE, CLASS_DEVICE, &mut device)?;
        state.allocate(io, root, DEVICE, SUBDEVICE, CLASS_SUBDEVICE, &mut [0; 4])?;
        let mut vas = [0; NvVaspaceAllocParams::SIZE];
        NvVaspaceAllocParams {
            va_size: 1 << 40,
            big_page_size: 65536,
            ..Default::default()
        }
        .to_bytes(&mut vas)
        .map_err(|_| NvStatus::INVALID_DATA)?;
        state.allocate(io, root, DEVICE, SPACE, CLASS_VASPACE_FERMI, &mut vas)
    })();
    if let Err(error) = setup {
        // No DMA page has been published. State retains tables if FREE fails.
        state.free(io, root, 0, root)?;
        return Err(error);
    }
    Ok(root)
}

struct Mapping<P> {
    owner: Owner,
    root: u32,
    token: u64, // zero means retained pending root retirement
    va: u64,
    bytes: u64,
    pin: P,
}

pub(crate) struct AccelMaps<P> {
    entries: Vec<Mapping<P>>,
    token: u64,
}

impl<P: Pin> AccelMaps<P> {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            token: 0,
        }
    }

    pub fn map(
        &mut self,
        state: &mut State,
        io: &mut impl Rpc,
        owner: Owner,
        pin: P,
        va: u64,
        bytes: u64,
        read_only: bool,
    ) -> Result<u64, NvStatus> {
        // Match NVDQueueBridge.hpp and rm_dispatch.rs::MAX_SYSTEM_BYTES.
        if owner.0 == 0
            || owner.1 == 0
            || bytes == 0
            || bytes > 64 << 20
            || bytes % PAGE != 0
            || va % PAGE != 0
            || va < USER_VA_START
            || va > CONTEXT_VA_START - bytes
        {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        if !state.ready()
            || self
                .entries
                .iter()
                .any(|m| m.owner == owner && m.token == 0)
        {
            return Err(NvStatus::INVALID_STATE);
        }
        let pages = pages(&pin, bytes)?;
        let token = self
            .token
            .checked_add(1)
            .ok_or(NvStatus::INSUFFICIENT_RESOURCES)?;
        self.entries
            .try_reserve(1)
            .map_err(|_| NvStatus::INSUFFICIENT_RESOURCES)?;
        let root = match self.entries.iter().find(|m| m.owner == owner) {
            Some(m) => m.root,
            None => open(state, io)?,
        };
        let result =
            state.map_with_access(io, root, SPACE, IMPORT, 0, va, bytes, &pages, read_only);
        let uncertain = state
            .spaces
            .iter()
            .find(|s| s.client == root && s.object == SPACE)
            .is_none_or(|s| s.poisoned);
        if !uncertain && result == Ok(va) {
            self.token = token;
            self.entries.push(Mapping {
                owner,
                root,
                token,
                va,
                bytes,
                pin,
            });
            return Ok(token);
        }
        // A preflight rejection such as VA overlap leaves the space healthy.
        // Keep a failed publication pinned if any PTE may still be reachable.
        if uncertain || result.is_ok() {
            self.entries.push(Mapping {
                owner,
                root,
                token: 0,
                va,
                bytes,
                pin,
            });
        }
        self.retire_if_idle(state, io, root)?;
        Err(result.err().unwrap_or(NvStatus::INVALID_STATE))
    }

    pub fn unmap(
        &mut self,
        state: &mut State,
        io: &mut impl Rpc,
        owner: Owner,
        token: u64,
    ) -> Result<(), NvStatus> {
        let at = self
            .entries
            .iter()
            .position(|m| token != 0 && m.token == token && m.owner == owner)
            .ok_or(NvStatus::INVALID_ARGUMENT)?;
        let m = &mut self.entries[at];
        let root = m.root;
        m.token = 0;
        let result = state.unmap(io, root, SPACE, IMPORT, m.va, m.bytes);
        // Hold the last pin through root teardown too, so a failed FREE can
        // be retried at stop without losing track of the root.
        if result.is_ok() && self.entries.iter().any(|m| m.root == root && m.token != 0) {
            self.entries.swap_remove(at);
        } else {
            self.retire_if_idle(state, io, root)?;
        }
        result
    }

    fn retire_if_idle(
        &mut self,
        state: &mut State,
        io: &mut impl Rpc,
        root: u32,
    ) -> Result<(), NvStatus> {
        if !self.entries.iter().any(|m| m.root == root && m.token != 0) {
            state.free(io, root, 0, root)?;
            self.entries.retain(|m| m.root != root);
        }
        Ok(())
    }

    // Called before GSP stop. A failed FREE may leave the GPU using the PDB.
    // Leave those descriptors wired for the rest of this boot.
    pub fn close(&mut self, state: &mut State, io: &mut impl Rpc) -> Result<(), NvStatus> {
        let mut result = Ok(());
        while let Some(root) = self.entries.last().map(|m| m.root) {
            let free = state.free(io, root, 0, root);
            self.entries.retain(|m| {
                if m.root == root && free.is_err() {
                    m.pin.quarantine();
                }
                m.root != root
            });
            result = result.and(free);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu_rm::tests::setup;
    use core::cell::Cell;
    use nv_core::mmu::v2_map::{APERTURE_SYSMEM_COHERENT, encode_v2_pte};

    const TASK: Owner = (1, 2);
    const VA: u64 = USER_VA_START;

    #[derive(Default)]
    struct Counts {
        released: Cell<usize>,
        quarantined: Cell<usize>,
    }

    struct Mock<'a>(&'a Counts, u64, u64);
    impl Pin for Mock<'_> {
        fn segment(&self, offset: u64) -> Result<(u64, u64), NvStatus> {
            Ok((self.1 + 4 * offset, self.2))
        }
        fn quarantine(&self) {
            self.0.quarantined.set(self.0.quarantined.get() + 1);
        }
    }
    impl Drop for Mock<'_> {
        fn drop(&mut self) {
            self.0.released.set(self.0.released.get() + 1);
        }
    }
    fn pin(counts: &Counts) -> Mock<'_> {
        Mock(counts, 0x1000_0000, PAGE)
    }

    #[test]
    fn fixed_import_uses_scatter_iovas_protection_and_owner_bound_tokens() {
        let (mut rm, mut io, _) = setup();
        let counts = Counts::default();
        let mut maps = AccelMaps::new();
        let a = maps
            .map(&mut rm, &mut io, TASK, pin(&counts), VA, 2 * PAGE, true)
            .unwrap();
        for phys in [0x1000_0000, 0x1000_4000] {
            let pte = encode_v2_pte(phys, APERTURE_SYSMEM_COHERENT, 0, true, true);
            assert!(io.words.values().any(|v| *v == pte as u32));
        }
        assert!(
            maps.map(&mut rm, &mut io, TASK, pin(&counts), VA + PAGE, PAGE, false)
                .is_err()
        );
        assert_eq!(counts.released.get(), 1);
        let b = maps
            .map(&mut rm, &mut io, (1, 3), pin(&counts), VA, PAGE, false)
            .unwrap();
        assert_ne!(a, b);
        assert_ne!(maps.entries[0].root, maps.entries[1].root);
        assert!(maps.unmap(&mut rm, &mut io, (1, 3), a).is_err());
        assert!(maps.unmap(&mut rm, &mut io, (9, 2), a).is_err());
        maps.unmap(&mut rm, &mut io, TASK, a).unwrap();
        assert!(maps.unmap(&mut rm, &mut io, TASK, a).is_err());
        maps.close(&mut rm, &mut io).unwrap();
        assert_eq!(counts.released.get(), 3);
        assert_eq!(rm.roots.len(), 1); // setup's independent RM client
    }

    #[test]
    fn rejects_invalid_segments_and_ranges_before_rm_publication() {
        let (mut rm, mut io, _) = setup();
        let counts = Counts::default();
        let mut maps = AccelMaps::new();
        assert_eq!(
            pages(&Mock(&counts, PAGE, 2 * PAGE), 2 * PAGE).unwrap(),
            [PAGE, 2 * PAGE]
        );
        for (base, size) in [
            (0, PAGE),
            (1, PAGE),
            (PAGE, 0),
            (PAGE, 1),
            (PAGE, 2 * PAGE),
            (1 << DMA_BITS, PAGE),
            (u64::MAX - PAGE + 1, PAGE),
        ] {
            assert!(
                maps.map(
                    &mut rm,
                    &mut io,
                    TASK,
                    Mock(&counts, base, size),
                    VA,
                    PAGE,
                    false
                )
                .is_err()
            );
        }
        for (address, size) in [
            (0, PAGE),
            (VA + 1, PAGE),
            (VA, 0),
            (VA, PAGE + 1),
            (VA, (64 << 20) + PAGE),
            (CONTEXT_VA_START - PAGE, 2 * PAGE),
        ] {
            assert!(
                maps.map(&mut rm, &mut io, TASK, pin(&counts), address, size, false)
                    .is_err()
            );
        }
        assert_eq!(rm.roots.len(), 1);
        assert!(maps.entries.is_empty());
    }

    #[test]
    fn failed_publication_blocks_task_and_holds_pins_until_root_retirement() {
        let (mut rm, mut io, _) = setup();
        let counts = Counts::default();
        let mut maps = AccelMaps::new();
        let a = maps
            .map(&mut rm, &mut io, TASK, pin(&counts), VA, PAGE, false)
            .unwrap();
        io.fail_invalidate = true;
        assert!(
            maps.map(&mut rm, &mut io, TASK, pin(&counts), VA + PAGE, PAGE, false)
                .is_err()
        );
        assert_eq!(counts.released.get(), 0);
        io.fail_invalidate = false;
        assert!(
            maps.map(
                &mut rm,
                &mut io,
                TASK,
                pin(&counts),
                VA + 2 * PAGE,
                PAGE,
                false
            )
            .is_err()
        );
        assert_eq!(counts.released.get(), 1);
        assert!(maps.unmap(&mut rm, &mut io, TASK, a).is_err());
        assert_eq!(counts.released.get(), 3);
        assert_eq!(rm.roots.len(), 1);
        assert!(maps.entries.is_empty());
    }

    #[test]
    fn last_pin_survives_failed_free_until_stop_retries() {
        let (mut rm, mut io, _) = setup();
        let counts = Counts::default();
        let mut maps = AccelMaps::new();
        let a = maps
            .map(&mut rm, &mut io, TASK, pin(&counts), VA, PAGE, false)
            .unwrap();
        let b = maps
            .map(&mut rm, &mut io, TASK, pin(&counts), VA + PAGE, PAGE, false)
            .unwrap();
        assert_eq!(maps.entries[0].root, maps.entries[1].root);
        maps.unmap(&mut rm, &mut io, TASK, a).unwrap();
        assert_eq!(counts.released.get(), 1);
        io.fail_free = true;
        assert!(maps.unmap(&mut rm, &mut io, TASK, b).is_err());
        assert_eq!(counts.released.get(), 1);
        io.fail_free = false;
        maps.close(&mut rm, &mut io).unwrap();
        assert_eq!(counts.released.get(), 2);
        assert_eq!(counts.quarantined.get(), 0);
    }

    #[test]
    fn failed_unmap_and_root_free_quarantine_descriptor_at_stop() {
        let (mut rm, mut io, _) = setup();
        let counts = Counts::default();
        let mut maps = AccelMaps::new();
        let a = maps
            .map(&mut rm, &mut io, TASK, pin(&counts), VA, PAGE, false)
            .unwrap();
        io.fail_invalidate = true;
        io.fail_free = true;
        assert!(maps.unmap(&mut rm, &mut io, TASK, a).is_err());
        assert_eq!(counts.released.get(), 0);
        assert!(!rm.ready());
        assert!(maps.close(&mut rm, &mut io).is_err());
        assert_eq!(counts.quarantined.get(), 1);
        assert_eq!(rm.roots.len(), 2);
    }
}
