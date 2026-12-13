//! Per-session ownership of CPU-RM VASpace objects. GSP handle allocation and
//! page-directory construction follow reference/nvdriver/kernel ga10x objects.

use alloc::vec::Vec;
use nv_core::gpu::ga10x_gsp::StaticInfo;
use nv_core_abi::NvStatus;
use nvd_uapi::{NvMemoryAllocParams, NvVaspaceAllocParams, WireStruct, mem_attr};

use crate::gpu_vm::{Heap, PAGE, Space, Span, VmIo};

#[path = "accel_maps.rs"]
pub(crate) mod accel_maps;
#[path = "gpu_engine.rs"]
mod engine;
const USER_VA_START: u64 = 64 << 30;
pub(crate) const CONTEXT_VA_START: u64 = 960 << 30;

struct Memory {
    client: u32,
    object: u32,
    span: Span,
}
struct Mapping {
    client: u32,
    space: u32,
    object: u32,
    va: u64,
    bytes: u64,
}

pub(crate) trait Rpc: VmIo {
    fn process_id(&self) -> u32 {
        0
    }
    fn alloc(
        &mut self,
        client: u32,
        parent: u32,
        object: u32,
        class: u32,
        params: &mut [u8],
    ) -> Result<(), NvStatus>;
    fn free(&mut self, client: u32, parent: u32, object: u32) -> Result<(), NvStatus>;
    fn control(&mut self, _: u32, _: u32, _: u32, _: &mut [u8]) -> Result<(), NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn internal(&mut self, _: u32, _: &mut [u8]) -> Result<(), NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn system_alloc(&mut self, _: u64) -> Result<u64, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn system_free(&mut self, _: u64) -> Result<(), NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn zero_vram(&mut self, base: u64, bytes: u64) -> Result<(), NvStatus> {
        for off in (0..bytes).step_by(4) {
            self.write32(base + off, 0)?;
        }
        self.flush()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[derive(Default)]
    pub(crate) struct Io {
        pub(crate) words: BTreeMap<u64, u32>,
        pub(crate) fail_free: bool,
        pub(super) fail_invalidate: bool,
        calls: Vec<(u32, u32, u32)>,
        pub fail_flush: bool,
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
            if self.fail_invalidate {
                Err(NvStatus::INVALID_STATE)
            } else {
                Ok(())
            }
        }
        fn copy_server(&mut self, _: u32, _: u32, params: &mut [u8]) -> Result<(), NvStatus> {
            assert_eq!(params.len(), 0xb8);
            Ok(())
        }
    }
    impl Rpc for Io {
        fn alloc(
            &mut self,
            client: u32,
            _: u32,
            object: u32,
            class: u32,
            _: &mut [u8],
        ) -> Result<(), NvStatus> {
            self.calls.push((client, object, class));
            Ok(())
        }
        fn free(&mut self, client: u32, _: u32, object: u32) -> Result<(), NvStatus> {
            if self.fail_free {
                return Err(NvStatus(nvd_uapi::NvStatus::NOT_READY.0));
            }
            self.calls.push((client, object, u32::MAX));
            Ok(())
        }
    }

    pub(super) fn setup() -> (State, Io, u32) {
        let mut state = State::default();
        let mut info = StaticInfo {
            heap_base: 16 << 20,
            heap_limit: (256 << 20) - 1,
            fb_length: 256 << 20,
            ..Default::default()
        };
        state.reserve(&mut info, 64 << 20).unwrap();
        assert_eq!(info.heap_base, (40 << 20) - PAGE);
        let mut io = Io::default();
        let root = state.open(&mut io).unwrap();
        let mut params = [0; NvVaspaceAllocParams::SIZE];
        NvVaspaceAllocParams {
            va_size: 1 << 40,
            big_page_size: 65536,
            ..Default::default()
        }
        .to_bytes(&mut params)
        .unwrap();
        state
            .allocate(&mut io, root, 2, 3, 0x90f1, &mut params)
            .unwrap();
        (state, io, root)
    }

    #[test]
    fn vram_and_system_mappings_have_owned_ranges_and_confirmed_teardown() {
        let (mut state, mut io, root) = setup();
        let mut params = [0; NvMemoryAllocParams::SIZE];
        NvMemoryAllocParams {
            owner: root,
            size: PAGE,
            alignment: PAGE,
            attr: mem_attr::PHYSICALITY_CONTIGUOUS | mem_attr::COHERENCY_WRITE_COMBINE,
            ..Default::default()
        }
        .to_bytes(&mut params)
        .unwrap();
        state
            .allocate(&mut io, root, 2, 4, 0x40, &mut params)
            .unwrap();
        let memory = NvMemoryAllocParams::from_bytes(&params).unwrap();
        assert!(memory.offset >= 16 << 20 && memory.offset + memory.size <= (40 << 20) - PAGE);
        assert!(state.vram_range(root + 1, 4, 0, PAGE).is_err());
        assert!(state.vram_range(root, 4, PAGE, PAGE).is_err());
        let va = state.map(&mut io, root, 3, 4, 0, 0, PAGE, &[]).unwrap();
        assert!(state.free(&mut io, root, 2, 4).is_err());
        assert!(state.map(&mut io, root, 3, 4, 0, va, PAGE, &[]).is_err());
        let system = state
            .map(&mut io, root, 3, 5, 0, 0, PAGE, &[0x20000000])
            .unwrap();
        assert_ne!(system, va);
        assert!(state.unmap(&mut io, root, 3, 4, va, 2 * PAGE).is_err());
        state.unmap(&mut io, root, 3, 4, va, PAGE).unwrap();
        state.free(&mut io, root, 2, 4).unwrap();
        state.free(&mut io, root, 0, root).unwrap();
        assert!(
            state.roots.is_empty()
                && state.spaces.is_empty()
                && state.memories.is_empty()
                && state.mappings.is_empty()
        );
    }

    #[test]
    fn uncertain_root_free_keeps_vram_and_refuses_new_publications() {
        let (mut state, mut io, root) = setup();
        let count = state.spaces.len();
        io.fail_free = true;
        assert!(state.free(&mut io, root, 0, root).is_err());
        assert_eq!(state.spaces.len(), count);
        assert!(state.open(&mut io).is_err());
        assert!(
            state
                .map(&mut io, root, 3, 5, 0, 0, PAGE, &[0x20000000])
                .is_err()
        );
        io.fail_free = false;
        state.free(&mut io, root, 0, root).unwrap();
        assert!(state.spaces.is_empty());
    }
}

pub(crate) struct State {
    heap: Option<Heap>,
    engine_heap: Option<Heap>,
    engine: engine::Engine,
    roots: Vec<u32>,
    spaces: Vec<Space>,
    next_root: u32,
    poisoned: bool,
    memories: Vec<Memory>,
    mappings: Vec<Mapping>,
    subdevices: Vec<(u32, u32)>,
    next_va: u64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            heap: None,
            engine_heap: None,
            engine: engine::Engine::default(),
            roots: Vec::new(),
            spaces: Vec::new(),
            next_root: 0xc1d1_0000,
            poisoned: false,
            memories: Vec::new(),
            mappings: Vec::new(),
            subdevices: Vec::new(),
            next_va: USER_VA_START,
        }
    }
}

impl State {
    pub(crate) fn ready(&self) -> bool {
        !self.poisoned && self.heap.is_some() && self.engine_heap.is_some()
    }

    /// Partition before starting display. GPU VM and display can never allocate
    /// from the same physical range, including across display reconnects.
    pub fn reserve(&mut self, info: &mut StaticInfo, bar1_bytes: u64) -> Result<(), NvStatus> {
        if self.heap.is_some() {
            return Ok(());
        }
        let start = info
            .heap_base
            .max(16 << 20)
            .checked_next_multiple_of(PAGE)
            .ok_or(NvStatus::INVALID_DATA)?;
        let end = info
            .heap_limit
            .checked_add(1)
            .ok_or(NvStatus::INVALID_DATA)?
            & !(PAGE - 1);
        // Preserve space for display's BAR1 readback probe above heap_base.
        // This first CPU-visible heap is deliberately bounded by the verified
        // identity aperture; high-VRAM BAR1 window remapping is separate work.
        let visible = bar1_bytes
            .checked_sub(start + 2 * PAGE)
            .ok_or(NvStatus::INSUFFICIENT_RESOURCES)?;
        let bytes = ((end
            .checked_sub(start)
            .ok_or(NvStatus::INSUFFICIENT_RESOURCES)?
            / 2)
        .min(visible / 2))
            & !(PAGE - 1);
        if bytes < 1 << 20 {
            return Err(NvStatus::INSUFFICIENT_RESOURCES);
        }
        let split = start + bytes;
        self.heap = Some(Heap::new(start, split)?);
        info.heap_base = split;
        // Private GR buffers need not be CPU-visible through BAR1. Reserve
        // half the remaining CPU-RM range at the opposite end. Leave the
        // middle for display, including its BAR1 tables and scanout buffers.
        let engine_bytes = ((end - split) / 2) & !(PAGE - 1);
        self.engine_heap = Some(Heap::new(end - engine_bytes, end)?);
        info.heap_limit = end - engine_bytes - 1;
        Ok(())
    }

    pub fn open(&mut self, io: &mut impl Rpc) -> Result<u32, NvStatus> {
        if self.poisoned || self.heap.is_none() {
            return Err(NvStatus::INVALID_STATE);
        }
        self.roots
            .try_reserve(1)
            .map_err(|_| NvStatus::INSUFFICIENT_RESOURCES)?;
        let root = self.next_root;
        self.next_root = root
            .checked_add(1)
            .filter(|next| *next < 0xc1df_0000)
            .ok_or(NvStatus::INSUFFICIENT_RESOURCES)?;
        // gsp_route.rs::ensure_client / display.rs::Backend::open: root
        // GSP_RM_ALLOC class 0, 120-byte NV0000_ALLOC_PARAMETERS.
        let mut params = [0; 120];
        params[..4].copy_from_slice(&root.to_le_bytes());
        params[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        params[8..16].copy_from_slice(b"NVDMetal");
        // Record before RPC so a timed-out constructor can still be retired.
        self.roots.push(root);
        if let Err(error) = io.alloc(root, 0, root, 0, &mut params) {
            self.poisoned = true;
            return Err(error);
        }
        Ok(root)
    }

    pub fn allocate(
        &mut self,
        io: &mut impl Rpc,
        client: u32,
        parent: u32,
        object: u32,
        class: u32,
        params: &mut [u8],
    ) -> Result<(), NvStatus> {
        if self.poisoned || !self.roots.contains(&client) {
            return Err(NvStatus::INVALID_CLIENT);
        }
        match class {
            0x80 => io.alloc(client, parent, object, class, params),
            0x2080 => {
                self.subdevices
                    .try_reserve(1)
                    .map_err(|_| NvStatus::INSUFFICIENT_RESOURCES)?;
                io.alloc(client, parent, object, class, params)?;
                self.subdevices.push((client, object));
                Ok(())
            }
            0x40 => {
                let mut args = NvMemoryAllocParams::from_bytes(params)
                    .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
                let supported = NvMemoryAllocParams {
                    owner: args.owner,
                    attr: args.attr,
                    size: args.size,
                    alignment: args.alignment,
                    ..Default::default()
                };
                let attr = mem_attr::PHYSICALITY_CONTIGUOUS | mem_attr::COHERENCY_WRITE_COMBINE;
                if args != supported
                    || args.owner != client
                    || args.attr != attr
                    || args.size == 0
                    || !matches!(args.alignment, 0 | 4096 | 65536)
                {
                    return Err(NvStatus::NOT_SUPPORTED);
                }
                self.memories
                    .try_reserve(1)
                    .map_err(|_| NvStatus::INSUFFICIENT_RESOURCES)?;
                let bytes = args
                    .size
                    .checked_next_multiple_of(PAGE)
                    .ok_or(NvStatus::INVALID_ARGUMENT)?;
                let span = self
                    .heap
                    .as_mut()
                    .ok_or(NvStatus::INVALID_STATE)?
                    .allocate(bytes, args.alignment.max(PAGE))?;
                // Record before zeroing so any bus error retains this allocation.
                self.memories.push(Memory {
                    client,
                    object,
                    span,
                });
                for off in (0..bytes).step_by(4) {
                    if let Err(error) = io.write32(span.base + off, 0) {
                        self.poisoned = true;
                        return Err(error);
                    }
                }
                io.flush()?;
                args.offset = span.base;
                args.size = bytes;
                args.limit = bytes - 1;
                args.alignment = args.alignment.max(PAGE);
                args.to_bytes(params)
                    .map_err(|_| NvStatus::INVALID_ARGUMENT)
            }
            0x90f1 => {
                let args = NvVaspaceAllocParams::from_bytes(params)
                    .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
                if args.index != 0
                    || args.flags != 0
                    || args.va_start_internal != 0
                    || args.va_limit_internal != 0
                    || args.pasid != 0
                    || args.va_base != 0
                    || !matches!(args.big_page_size, 0 | 65536)
                {
                    return Err(NvStatus::NOT_SUPPORTED);
                }
                if self
                    .spaces
                    .iter()
                    .any(|space| space.client == client && space.object == object)
                {
                    return Err(NvStatus::INVALID_STATE);
                }
                let space = Space::new(client, object, args.va_size)?;
                self.spaces
                    .try_reserve(1)
                    .map_err(|_| NvStatus::INSUFFICIENT_RESOURCES)?;
                io.alloc(client, parent, object, class, params)?;
                self.spaces.push(space);
                let space = self.spaces.last_mut().ok_or(NvStatus::INVALID_STATE)?;
                let result =
                    space.initialize(self.heap.as_mut().ok_or(NvStatus::INVALID_STATE)?, io);
                if result.is_err() {
                    // Root FREE, rather than a fabricated success, is the only
                    // recovery boundary for a partially installed page directory.
                    self.poisoned = true;
                }
                result
            }
            0xa06c => self.group_alloc(io, client, parent, object, params),
            0xc46f => self.channel_alloc(io, client, parent, object, params),
            0xc5c0 | 0xc597 | 0xc5b5 => {
                self.engine_object(io, client, parent, object, class, params)
            }
            _ => Err(NvStatus::NOT_SUPPORTED),
        }
    }

    pub fn free(
        &mut self,
        io: &mut impl Rpc,
        client: u32,
        parent: u32,
        object: u32,
    ) -> Result<(), NvStatus> {
        if !self.roots.contains(&client) {
            return Err(NvStatus::INVALID_CLIENT);
        }
        if self.memory_in_use(client, object) {
            return Err(NvStatus::INVALID_STATE);
        }
        if let Some(at) = self
            .memories
            .iter()
            .position(|memory| memory.client == client && memory.object == object)
        {
            if self
                .mappings
                .iter()
                .any(|map| map.client == client && map.object == object)
            {
                return Err(NvStatus::INVALID_STATE);
            }
            let memory = self.memories.swap_remove(at);
            return self
                .heap
                .as_mut()
                .ok_or(NvStatus::INVALID_STATE)?
                .release(memory.span);
        }
        if let Err(error) = io.free(client, parent, object) {
            self.poisoned = true;
            return Err(error);
        }
        if object == client {
            self.retire_engine(io, client)?;
            self.subdevices.retain(|s| s.0 != client);
            self.roots.retain(|root| *root != client);
            let heap = self.heap.as_mut().ok_or(NvStatus::INVALID_STATE)?;
            for at in (0..self.spaces.len()).rev() {
                if self.spaces[at].client == client {
                    self.spaces.swap_remove(at).retire(heap);
                }
            }
            for at in (0..self.memories.len()).rev() {
                if self.memories[at].client == client {
                    let memory = self.memories.swap_remove(at);
                    let _ = heap.release(memory.span);
                }
            }
            self.mappings.retain(|map| map.client != client);
        } else if let Some(at) = self
            .spaces
            .iter()
            .position(|space| space.client == client && space.object == object)
        {
            self.spaces
                .swap_remove(at)
                .retire(self.heap.as_mut().ok_or(NvStatus::INVALID_STATE)?);
        } else {
            self.retire_group(io, client, object)?;
        }
        Ok(())
    }

    pub fn vram_range(
        &self,
        client: u32,
        object: u32,
        offset: u64,
        bytes: u64,
    ) -> Result<u64, NvStatus> {
        let memory = self
            .memories
            .iter()
            .find(|memory| memory.client == client && memory.object == object)
            .ok_or(NvStatus::INVALID_OBJECT_HANDLE)?;
        if bytes == 0
            || offset
                .checked_add(bytes)
                .is_none_or(|end| end > memory.span.bytes)
        {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        Ok(memory.span.base + offset)
    }

    #[cfg(test)]
    pub fn map(
        &mut self,
        io: &mut impl Rpc,
        client: u32,
        space: u32,
        object: u32,
        offset: u64,
        requested: u64,
        bytes: u64,
        pages: &[u64],
    ) -> Result<u64, NvStatus> {
        self.map_with_access(
            io, client, space, object, offset, requested, bytes, pages, false,
        )
    }

    pub(crate) fn map_with_access(
        &mut self,
        io: &mut impl Rpc,
        client: u32,
        space: u32,
        object: u32,
        offset: u64,
        requested: u64,
        bytes: u64,
        pages: &[u64],
        read_only: bool,
    ) -> Result<u64, NvStatus> {
        if self.poisoned {
            return Err(NvStatus::INVALID_STATE);
        }
        let vas = self
            .spaces
            .iter_mut()
            .find(|vas| vas.client == client && vas.object == space)
            .ok_or(NvStatus::INVALID_OBJECT_HANDLE)?;
        let va = if requested == 0 {
            self.next_va
        } else {
            requested
        };
        if bytes == 0
            || bytes % PAGE != 0
            || va % PAGE != 0
            || va
                .checked_add(bytes)
                .is_none_or(|end| end > vas.limit.min(CONTEXT_VA_START))
        {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        if self.mappings.iter().any(|map| {
            map.client == client
                && map.space == space
                && va < map.va + map.bytes
                && map.va < va + bytes
        }) {
            return Err(NvStatus::INVALID_STATE);
        }
        let vram = if let Some(memory) = self
            .memories
            .iter()
            .find(|memory| memory.client == client && memory.object == object)
        {
            if offset
                .checked_add(bytes)
                .is_none_or(|end| end > memory.span.bytes)
            {
                return Err(NvStatus::INVALID_ARGUMENT);
            }
            Some(memory.span.base + offset)
        } else {
            None
        };
        self.mappings
            .try_reserve(1)
            .map_err(|_| NvStatus::INSUFFICIENT_RESOURCES)?;
        vas.map_protected(
            self.heap.as_mut().ok_or(NvStatus::INVALID_STATE)?,
            io,
            va,
            pages,
            vram,
            bytes,
            false,
            read_only,
        )?;
        self.mappings.push(Mapping {
            client,
            space,
            object,
            va,
            bytes,
        });
        if requested == 0 {
            self.next_va = (va + bytes)
                .checked_next_multiple_of(65536)
                .ok_or(NvStatus::INVALID_ARGUMENT)?;
        }
        Ok(va)
    }

    pub fn unmap(
        &mut self,
        io: &mut impl Rpc,
        client: u32,
        space: u32,
        object: u32,
        va: u64,
        bytes: u64,
    ) -> Result<(), NvStatus> {
        if self.memory_in_use(client, object) {
            return Err(NvStatus::INVALID_STATE);
        }
        let at = self
            .mappings
            .iter()
            .position(|map| {
                map.client == client
                    && map.space == space
                    && map.object == object
                    && map.va == va
                    && map.bytes == bytes
            })
            .ok_or(NvStatus::INVALID_ARGUMENT)?;
        let vas = self
            .spaces
            .iter_mut()
            .find(|vas| vas.client == client && vas.object == space)
            .ok_or(NvStatus::INVALID_OBJECT_HANDLE)?;
        vas.unmap(
            self.heap.as_mut().ok_or(NvStatus::INVALID_STATE)?,
            io,
            va,
            bytes,
        )?;
        self.mappings.swap_remove(at);
        Ok(())
    }
}
