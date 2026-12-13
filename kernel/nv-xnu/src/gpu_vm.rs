//! Host-owned TU106 MMU v2 address spaces and VRAM reservations.
//!
//! Sources: reference/nvdriver/src/nvidia/kernel/ga10x_mem.rs
//! (`vas_server_pdes`, `pde_vid`) and ga10x_objects.rs (`vas_kernel_side`).
//! Hardware access stays behind VmIo; this module contains no unsafe code.

use alloc::vec::Vec;
use nv_core::mmu::v2_map::{self, V2TableHost};
use nv_core_abi::NvStatus;

pub(crate) const PAGE: u64 = 4096;
pub(crate) const SERVER_START: u64 = 0x1_0000_0000;
pub(crate) const SERVER_BYTES: u64 = 0x2000_0000;
pub(crate) const COPY_SERVER_PDES: u32 = 0x90f1_0106;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    pub base: u64,
    pub bytes: u64,
}

/// Exclusive slice of the CPU-RM heap. The caller removes this slice from
/// the heap exposed to display before either allocator can publish resources.
pub(crate) struct Heap {
    start: u64,
    end: u64,
    used: Vec<Span>,
}

impl Heap {
    pub fn new(start: u64, end: u64) -> Result<Self, NvStatus> {
        if start == 0 || start % PAGE != 0 || end % PAGE != 0 || start >= end {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        Ok(Self {
            start,
            end,
            used: Vec::new(),
        })
    }

    pub fn allocate(&mut self, bytes: u64, align: u64) -> Result<Span, NvStatus> {
        if bytes == 0 || bytes % PAGE != 0 || align < PAGE || !align.is_power_of_two() {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        self.used
            .try_reserve(1)
            .map_err(|_| NvStatus::INSUFFICIENT_RESOURCES)?;
        let mut base = self
            .start
            .checked_next_multiple_of(align)
            .ok_or(NvStatus::INVALID_ARGUMENT)?;
        // Keep spans ordered so first-fit visits each allocation at most once.
        // Desktop workloads can own thousands of page tables across VASpaces.
        let mut at = 0;
        for span in &self.used {
            if base.checked_add(bytes).is_some_and(|end| end <= span.base) {
                break;
            }
            base = (span.base + span.bytes)
                .checked_next_multiple_of(align)
                .ok_or(NvStatus::INVALID_ARGUMENT)?;
            at += 1;
        }
        if base.checked_add(bytes).is_none_or(|end| end > self.end) {
            return Err(NvStatus::INSUFFICIENT_RESOURCES);
        }
        let span = Span { base, bytes };
        self.used.insert(at, span);
        Ok(span)
    }

    pub fn release(&mut self, span: Span) -> Result<(), NvStatus> {
        let at = self
            .used
            .iter()
            .position(|entry| *entry == span)
            .ok_or(NvStatus::INVALID_ARGUMENT)?;
        self.used.remove(at);
        Ok(())
    }
}

pub(crate) trait VmIo {
    fn read32(&mut self, phys: u64) -> Result<u32, NvStatus>;
    fn write32(&mut self, phys: u64, value: u32) -> Result<(), NvStatus>;
    fn flush(&mut self) -> Result<(), NvStatus>;
    fn invalidate(&mut self, root: u64) -> Result<(), NvStatus>;
    fn copy_server(&mut self, client: u32, object: u32, params: &mut [u8]) -> Result<(), NvStatus>;
}

/// A retained root includes all table allocations, even after an uncertain
/// publication. Never release it until GSP has confirmed object teardown.
pub(crate) struct Space {
    pub client: u32,
    pub object: u32,
    pub root: u64,
    pub limit: u64,
    tables: Vec<Span>,
    // ga10x_objects.rs::gr_object_alloc shares global GR mappings within
    // a VASpace. Private mappings are retired with their individual TSG.
    pub context_va: Heap,
    pub global_va: [u64; 12],
    pub ready: bool,
    pub poisoned: bool,
    journal: Vec<(u64, u64)>,
    dma_journal: Vec<u64>,
    unresolved: Vec<v2_map::UnresolvedDetach>,
    deferred: Vec<Span>,
}

impl Space {
    pub fn new(client: u32, object: u32, limit: u64) -> Result<Self, NvStatus> {
        if client == 0 || object == 0 || limit <= SERVER_START + SERVER_BYTES || limit > 1 << 40 {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        Ok(Self {
            client,
            object,
            root: 0,
            limit,
            tables: Vec::new(),
            context_va: Heap::new(crate::gpu_rm::CONTEXT_VA_START, 1020 << 30)?,
            global_va: [0; 12],
            ready: false,
            poisoned: false,
            journal: Vec::new(),
            dma_journal: Vec::new(),
            unresolved: Vec::new(),
            deferred: Vec::new(),
        })
    }

    /// Keep this Space on failure: a failed PRAMIN write or GSP RPC can leave
    /// tables referenced. The owning RM root is the retirement boundary.
    pub fn initialize(&mut self, heap: &mut Heap, io: &mut impl VmIo) -> Result<(), NvStatus> {
        if self.root != 0 || self.poisoned {
            return Err(NvStatus::INVALID_STATE);
        }
        self.tables
            .try_reserve(4)
            .map_err(|_| NvStatus::INSUFFICIENT_RESOURCES)?;
        let result = self.initialize_inner(heap, io);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn initialize_inner(&mut self, heap: &mut Heap, io: &mut impl VmIo) -> Result<(), NvStatus> {
        let mut pd = [0; 4];
        for address in &mut pd {
            let span = heap.allocate(PAGE, PAGE)?;
            self.tables.push(span);
            *address = span.base;
            for off in (0..PAGE).step_by(4) {
                io.write32(span.base + off, 0)?;
            }
        }
        self.root = pd[0];
        let shifts: [u32; 4] = [47, 38, 29, 21];
        for level in 0..3 {
            let mask = if level == 0 { 3 } else { 0x1ff };
            let at = pd[level] + ((SERVER_START >> shifts[level]) & mask) * 8;
            let entry = (pd[level + 1] >> 4) | 2;
            io.write32(at, entry as u32)?;
            io.write32(at + 4, (entry >> 32) as u32)?;
        }
        io.flush()?;
        let mut params = [0u8; 0xb8];
        let put64 = |out: &mut [u8], at: usize, value: u64| {
            out[at..at + 8].copy_from_slice(&value.to_le_bytes())
        };
        put64(&mut params, 8, 0x20_0000);
        put64(&mut params, 0x10, SERVER_START);
        put64(&mut params, 0x18, SERVER_START + SERVER_BYTES - 1);
        params[0x20..0x24].copy_from_slice(&4u32.to_le_bytes());
        for level in 0..4 {
            let at = 0x28 + level * 24;
            put64(&mut params, at, pd[level]);
            put64(&mut params, at + 8, if level == 0 { 0x20 } else { PAGE });
            params[at + 16..at + 20].copy_from_slice(&1u32.to_le_bytes());
            params[at + 20..at + 24].copy_from_slice(&shifts[level].to_le_bytes());
        }
        io.copy_server(self.client, self.object, &mut params)?;
        self.ready = true;
        Ok(())
    }

    #[cfg(test)]
    pub fn map(
        &mut self,
        heap: &mut Heap,
        io: &mut impl VmIo,
        va: u64,
        pages: &[u64],
        vram: Option<u64>,
        bytes: u64,
    ) -> Result<(), NvStatus> {
        self.map_protected(heap, io, va, pages, vram, bytes, false, false)
    }

    /// Kernel GR buffers use privilege bit 5 and read-only bit 6, as
    /// ga10x_mem.rs::pte/map4k_flags. Apply protection before leaf publication.
    pub fn map_protected(
        &mut self,
        heap: &mut Heap,
        io: &mut impl VmIo,
        va: u64,
        pages: &[u64],
        vram: Option<u64>,
        bytes: u64,
        privileged: bool,
        read_only: bool,
    ) -> Result<(), NvStatus> {
        if !self.ready || self.poisoned {
            return Err(NvStatus::INVALID_STATE);
        }
        if bytes == 0
            || bytes % PAGE != 0
            || va % PAGE != 0
            || va.checked_add(bytes).is_none_or(|end| end > self.limit)
        {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        if va < SERVER_START + SERVER_BYTES && va + bytes > SERVER_START {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let root = self.root;
        let mut host = TableHost {
            heap,
            io,
            space: self,
            pages,
            privileged,
        };
        let status = match vram {
            Some(phys) => {
                v2_map::map_vram_range(&mut host, root, va, phys, bytes, 0, read_only, false)
            }
            None => {
                if pages.len() as u64 != bytes / PAGE {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                v2_map::map_sysmem_range(&mut host, root, va, 0, bytes / PAGE, 0, read_only, true)
            }
        };
        if status.0 != 0 {
            self.poisoned = true;
            return Err(status);
        }
        Ok(())
    }

    pub fn unmap(
        &mut self,
        heap: &mut Heap,
        io: &mut impl VmIo,
        va: u64,
        bytes: u64,
    ) -> Result<(), NvStatus> {
        if !self.ready || self.poisoned {
            return Err(NvStatus::INVALID_STATE);
        }
        let root = self.root;
        let status = v2_map::unmap_range(
            &mut TableHost {
                heap,
                io,
                space: self,
                pages: &[],
                privileged: false,
            },
            root,
            va,
            bytes,
        );
        if status.0 != 0 {
            self.poisoned = true;
            return Err(status);
        }
        Ok(())
    }

    /// Only call after successful GSP root/object FREE; server PD0 tables are
    /// firmware-owned and are deliberately absent from our allocation list.
    pub fn retire(self, heap: &mut Heap) {
        for span in self.tables {
            let _ = heap.release(span);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct Io {
        words: BTreeMap<u64, u32>,
        server: Vec<u8>,
        invalidations: usize,
        fail_copy: bool,
        fail_flush: bool,
    }

    impl Io {
        fn word64(&self, at: u64) -> u64 {
            u64::from(*self.words.get(&at).unwrap_or(&0))
                | (u64::from(*self.words.get(&(at + 4)).unwrap_or(&0)) << 32)
        }
        fn pte(&self, root: u64, va: u64) -> u64 {
            let mut table = root;
            for (shift, mask) in [(47, 3), (38, 0x1ff), (29, 0x1ff)] {
                let entry = self.word64(table + ((va >> shift) & mask) * 8);
                if entry == 0 {
                    return 0;
                }
                assert_eq!(entry & 7, 2);
                table = (entry >> 8) << 12;
            }
            let entry = self.word64(table + ((va >> 21) & 0xff) * 16 + 8);
            if entry == 0 {
                return 0;
            }
            table = (entry >> 8) << 12;
            self.word64(table + ((va >> 12) & 0x1ff) * 8)
        }
    }
    impl VmIo for Io {
        fn read32(&mut self, phys: u64) -> Result<u32, NvStatus> {
            Ok(*self.words.get(&phys).unwrap_or(&0))
        }
        fn write32(&mut self, phys: u64, value: u32) -> Result<(), NvStatus> {
            self.words.insert(phys, value);
            Ok(())
        }
        fn flush(&mut self) -> Result<(), NvStatus> {
            if self.fail_flush {
                Err(NvStatus::INVALID_STATE)
            } else {
                Ok(())
            }
        }
        fn invalidate(&mut self, _: u64) -> Result<(), NvStatus> {
            self.invalidations += 1;
            Ok(())
        }
        fn copy_server(
            &mut self,
            client: u32,
            object: u32,
            params: &mut [u8],
        ) -> Result<(), NvStatus> {
            assert_eq!((client, object), (1, 2));
            self.server = params.to_vec();
            if self.fail_copy {
                Err(NvStatus::INVALID_STATE)
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn heap_has_exclusive_aligned_spans_and_checks_release() {
        let mut heap = Heap::new(0x1000000, 0x1010000).unwrap();
        let a = heap.allocate(PAGE, PAGE).unwrap();
        let b = heap.allocate(PAGE, 2 * PAGE).unwrap();
        assert_eq!(a.base, 0x1000000);
        assert_eq!(b.base, 0x1002000);
        heap.release(a).unwrap();
        assert!(heap.release(a).is_err());
        assert_eq!(heap.allocate(PAGE, PAGE).unwrap(), a);
        assert!(heap.allocate(u64::MAX & !(PAGE - 1), PAGE).is_err());
        assert!(heap.allocate(PAGE, 3 * PAGE).is_err());
    }

    #[test]
    fn split_vas_pdes_match_r580_and_dma_pages_map_and_unmap() {
        let mut heap = Heap::new(0x1000000, 0x1100000).unwrap();
        let mut io = Io::default();
        let mut space = Space::new(1, 2, 1 << 40).unwrap();
        space.initialize(&mut heap, &mut io).unwrap();
        assert!(space.ready);
        assert_eq!(io.server.len(), 0xb8);
        let word64 = |at| u64::from_le_bytes(io.server[at..at + 8].try_into().unwrap());
        assert_eq!(
            (word64(8), word64(0x10), word64(0x18)),
            (0x200000, SERVER_START, SERVER_START + SERVER_BYTES - 1)
        );
        assert_eq!(word64(0x28), space.root);
        assert_eq!(word64(0x30), 0x20);
        let reserved = space.tables[3];
        let before: Vec<_> = (0..PAGE)
            .step_by(4)
            .map(|off| io.words[&(reserved.base + off)])
            .collect();
        let va = 0x10_0000_0000;
        let pages = [0x1234000, 0x4567000];
        space
            .map(&mut heap, &mut io, va, &pages, None, 2 * PAGE)
            .unwrap();
        for (index, phys) in pages.into_iter().enumerate() {
            assert_eq!(
                io.pte(space.root, va + index as u64 * PAGE),
                v2_map::encode_v2_pte(phys, 2, 0, false, true)
            );
        }
        assert!(
            space
                .map(&mut heap, &mut io, SERVER_START, &pages, None, 2 * PAGE)
                .is_err()
        );
        space.unmap(&mut heap, &mut io, va, 2 * PAGE).unwrap();
        assert_eq!(io.pte(space.root, va), 0);
        assert!(io.invalidations >= 2);
        let after: Vec<_> = (0..PAGE)
            .step_by(4)
            .map(|off| io.words[&(reserved.base + off)])
            .collect();
        assert_eq!(before, after);
        space.retire(&mut heap);
        assert!(heap.used.is_empty());
    }

    #[test]
    fn failed_vas_publication_keeps_tables_until_confirmed_root_retirement() {
        let mut heap = Heap::new(0x1000000, 0x1100000).unwrap();
        let mut io = Io {
            fail_copy: true,
            ..Default::default()
        };
        let mut space = Space::new(1, 2, 1 << 40).unwrap();
        assert!(space.initialize(&mut heap, &mut io).is_err());
        assert!(!space.ready && space.poisoned);
        assert_eq!(heap.used.len(), 4);
        let before = io.words.clone();
        assert!(
            space
                .map(&mut heap, &mut io, 0x1000000000, &[0x1234000], None, PAGE)
                .is_err()
        );
        assert_eq!(before, io.words);
        space.retire(&mut heap);
        assert!(heap.used.is_empty());
    }

    #[test]
    fn failed_flush_stops_mapping_and_preserves_owned_tables() {
        let mut heap = Heap::new(0x1000000, 0x1100000).unwrap();
        let mut io = Io::default();
        let mut space = Space::new(1, 2, 1 << 40).unwrap();
        space.initialize(&mut heap, &mut io).unwrap();
        io.fail_flush = true;
        assert!(
            space
                .map(&mut heap, &mut io, 0x1000000000, &[0x1234000], None, PAGE)
                .is_err()
        );
        assert!(space.poisoned);
        assert!(!heap.used.is_empty());
    }

    #[test]
    fn kernel_context_leaves_are_privileged_before_publication() {
        let mut heap = Heap::new(0x1000000, 0x1200000).unwrap();
        let mut io = Io::default();
        let mut space = Space::new(1, 2, 1 << 40).unwrap();
        space.initialize(&mut heap, &mut io).unwrap();
        let va = 960 << 30;
        space
            .map_protected(&mut heap, &mut io, va, &[0x1234000], None, PAGE, true, true)
            .unwrap();
        assert_eq!(io.pte(space.root, va) & 0x65, 0x65); // valid, sysmem, privileged, read-only
        let user_va = 64 << 30;
        space
            .map(&mut heap, &mut io, user_va, &[0x1235000], None, PAGE)
            .unwrap();
        assert_eq!(io.pte(space.root, user_va) & 0x60, 0);
        space.retire(&mut heap);
        assert!(heap.used.is_empty());
    }
}

struct TableHost<'a, I> {
    heap: &'a mut Heap,
    io: &'a mut I,
    space: &'a mut Space,
    pages: &'a [u64],
    privileged: bool,
}

impl<I: VmIo> V2TableHost for TableHost<'_, I> {
    fn read32(&mut self, phys: u64) -> u32 {
        self.try_read32(phys).unwrap_or(u32::MAX)
    }
    fn write32(&mut self, phys: u64, value: u32) {
        let _ = self.try_write32(phys, value);
    }
    fn zero(&mut self, phys: u64, bytes: u64) {
        let _ = self.try_zero(phys, bytes);
    }
    fn try_read32(&mut self, phys: u64) -> Result<u32, NvStatus> {
        self.io.read32(phys)
    }
    fn try_write32(&mut self, phys: u64, value: u32) -> Result<(), NvStatus> {
        self.io.write32(phys, value)
    }
    fn try_write64(&mut self, phys: u64, mut value: u64) -> Result<(), NvStatus> {
        // MMU v2 valid leaves have bit 0; table pointers have bit 0 clear.
        // The private context range contains no pre-existing userspace leaves.
        if self.privileged && value & 1 != 0 {
            value |= 1 << 5;
        }
        self.io.write32(phys, value as u32)?;
        self.io.write32(phys + 4, (value >> 32) as u32)
    }
    fn try_zero(&mut self, phys: u64, bytes: u64) -> Result<(), NvStatus> {
        for off in (0..bytes).step_by(4) {
            self.io.write32(phys + off, 0)?;
        }
        Ok(())
    }
    fn alloc_vram(&mut self, bytes: u64, align: u64) -> Option<u64> {
        self.space.tables.try_reserve(1).ok()?;
        let span = self.heap.allocate(bytes, align).ok()?;
        self.space.tables.push(span);
        Some(span.base)
    }
    fn free_vram(&mut self, phys: u64, bytes: u64) {
        let span = Span { base: phys, bytes };
        if let Some(at) = self.space.tables.iter().position(|entry| *entry == span) {
            self.space.tables.swap_remove(at);
            let _ = self.heap.release(span);
        }
    }
    fn sysmem_dma(&mut self, page: u64) -> Option<u64> {
        self.pages.get(page as usize).copied()
    }
    fn flush_and_invalidate(&mut self, root: u64) -> NvStatus {
        self.io
            .flush()
            .and_then(|_| self.io.invalidate(root))
            .err()
            .unwrap_or(NvStatus::OK)
    }
    fn reserve_deferred_table_frees(&mut self, count: usize) -> bool {
        self.space.deferred.try_reserve(count).is_ok()
    }
    fn defer_table_free(&mut self, _: u64, phys: u64, bytes: u64) {
        self.space.deferred.push(Span { base: phys, bytes });
    }
    fn drain_deferred_table_frees(&mut self, _: u64) {
        while let Some(span) = self.space.deferred.pop() {
            self.free_vram(span.base, span.bytes);
        }
    }
    fn reserve_unresolved_detaches(&mut self, count: usize) -> bool {
        self.space.unresolved.try_reserve(count).is_ok()
    }
    fn record_unresolved_detach(&mut self, record: v2_map::UnresolvedDetach) {
        if let Some(old) = self.space.unresolved.iter_mut().find(|old| {
            old.pde3 == record.pde3
                && old.parent_addr == record.parent_addr
                && old.phys == record.phys
        }) {
            old.link_corrupt |= record.link_corrupt;
        } else {
            self.space.unresolved.push(record);
        }
    }
    fn peek_unresolved_detach(&self, root: u64, index: usize) -> Option<v2_map::UnresolvedDetach> {
        self.space
            .unresolved
            .iter()
            .filter(|entry| entry.pde3 == root)
            .nth(index)
            .copied()
    }
    fn pop_unresolved_detach_for_parent(
        &mut self,
        root: u64,
        parent: u64,
    ) -> Option<v2_map::UnresolvedDetach> {
        let at = self
            .space
            .unresolved
            .iter()
            .position(|entry| entry.pde3 == root && entry.parent_addr == parent)?;
        Some(self.space.unresolved.swap_remove(at))
    }
    fn retire_unresolved_detach(&mut self, root: u64, parent: u64, phys: u64) {
        self.space.unresolved.retain(|entry| {
            !(entry.pde3 == root && entry.parent_addr == parent && entry.phys == phys)
        });
    }
    fn has_corrupt_unresolved_detach(&self, root: u64) -> bool {
        self.space
            .unresolved
            .iter()
            .any(|entry| entry.pde3 == root && entry.link_corrupt)
    }
    fn has_unresolved_detach_in_range(&self, root: u64, base: u64, bytes: u64) -> bool {
        self.space.unresolved.iter().any(|entry| {
            entry.pde3 == root && entry.parent_addr >= base && entry.parent_addr - base < bytes
        })
    }
    fn journal_clear(&mut self) {
        self.space.journal.clear();
        self.space.dma_journal.clear();
    }
    fn journal_reserve_ptes(&mut self, count: usize) -> bool {
        self.space.journal.try_reserve(count).is_ok()
    }
    fn journal_push_pte(&mut self, at: u64, old: u64) -> bool {
        if self.space.journal.len() == self.space.journal.capacity() {
            return false;
        }
        self.space.journal.push((at, old));
        true
    }
    fn journal_pop_pte(&mut self) -> Option<(u64, u64)> {
        self.space.journal.pop()
    }
    fn journal_push_dma(&mut self, phys: u64) -> bool {
        if self.space.dma_journal.try_reserve(1).is_err() {
            return false;
        }
        self.space.dma_journal.push(phys);
        true
    }
    fn journal_get_dma(&self, index: usize) -> Option<u64> {
        self.space.dma_journal.get(index).copied()
    }
    fn set_map_unconfirmed(&mut self, value: bool) {
        self.space.poisoned |= value;
    }
}
