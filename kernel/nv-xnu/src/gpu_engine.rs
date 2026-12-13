//! Narrow TU106/R580 GR channel path. ABI and ordering are from
//! reference/nvdriver/src/nvidia/kernel/ga10x_objects.rs::{tsg_alloc,
//! channel_alloc,golden_run,gr_object_alloc,work_submit_token} and
//! ga10x.rs::{gr_buffer_info,device_info}. No hardware layouts are inferred.

use super::*;
use nv_core::gpu::gsp_gmc::rm_layout::CHANNEL_ALLOC_580;
use nvd_uapi::{NvChannelAllocParams, NvChannelGroupAllocParams};

// ga10x_objects.rs::{channel_alloc,work_submit_token}: reserve the first
// ChID block for internal work and encode the user ID in the low 12 bits.
// Firmware can reject an allocation before that encoding is exhausted.
const USER_CHIDS: core::ops::Range<u32> = 8..4096;
const GOLD_DEVICE: u32 = 0xcaf0_0000;
const GOLD_SUB: u32 = 0xcaf0_0001;
const GOLD_VAS: u32 = 0xbaba_0042;
const GOLD_GROUP: u32 = 0xcaf0_0002;
const GOLD_CHAN: u32 = 0xbaba_0045;

#[derive(Clone, Copy, Default)]
struct Buffer {
    base: u64,
    bytes: u64,
    system: bool,
}

struct Owned {
    client: u32,
    buffer: Buffer,
}

#[derive(Clone, Copy)]
struct Group {
    client: u32,
    object: u32,
    space: u32,
    method: [Buffer; 2],
    ready: bool,
    context: Option<[(Buffer, u64); 3]>,
    scheduled: bool,
}

#[derive(Clone, Copy)]
struct Channel {
    client: u32,
    object: u32,
    group: u32,
    cid: u32,
    userd: u32,
    ring: u32,
    instance: Buffer,
    ready: bool,
    compute: bool,
}

pub(super) struct Engine {
    groups: Vec<Group>,
    channels: Vec<Channel>,
    owned: Vec<Owned>,
    global: [Buffer; 12],
    context: [u64; 3],
    info_ready: bool,
    golden_done: bool,
}

impl Default for Engine {
    fn default() -> Self {
        Self {
            groups: Vec::new(),
            channels: Vec::new(),
            owned: Vec::new(),
            global: [Buffer::default(); 12],
            context: [0; 3],
            info_ready: false,
            golden_done: false,
        }
    }
}

fn put32(p: &mut [u8], at: usize, value: u32) {
    p[at..at + 4].copy_from_slice(&value.to_le_bytes());
}
fn put64(p: &mut [u8], at: usize, value: u64) {
    p[at..at + 8].copy_from_slice(&value.to_le_bytes());
}
fn get32(p: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(p[at..at + 4].try_into().unwrap_or([0; 4]))
}
fn descriptor(p: &mut [u8], at: usize, b: Buffer, bytes: u64) {
    put64(p, at, b.base);
    put64(p, at + 8, bytes);
    put32(p, at + 16, if b.system { 1 } else { 2 });
    put32(p, at + 20, if b.system { 0 } else { 1 });
}
fn rounded(bytes: u64) -> Result<u64, NvStatus> {
    bytes
        .checked_next_multiple_of(PAGE)
        .filter(|v| *v != 0 && *v <= 256 << 20)
        .ok_or(NvStatus(nvd_uapi::NvStatus::INVALID_LIMIT.0))
}

impl State {
    /// Keep ownership through partial construction and uncertain teardown.
    /// Global buffers use owner zero. Failed constructors wait for root FREE.
    fn engine_buffer(
        &mut self,
        io: &mut impl Rpc,
        client: u32,
        bytes: u64,
        alignment: u64,
        system: bool,
    ) -> Result<Buffer, NvStatus> {
        let bytes = rounded(bytes)?;
        let align = alignment.max(PAGE);
        if !align.is_power_of_two() || align > 256 << 20 {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        self.engine
            .owned
            .try_reserve(1)
            .map_err(|_| NvStatus::INSUFFICIENT_RESOURCES)?;
        let base = if system {
            io.system_alloc(bytes)?
        } else {
            self.engine_heap
                .as_mut()
                .ok_or(NvStatus::INVALID_STATE)?
                .allocate(bytes, align)?
                .base
        };
        let buffer = Buffer {
            base,
            bytes,
            system,
        };
        self.engine.owned.push(Owned { client, buffer });
        if !system {
            // ga10x_mem.rs::alloc zeroes every block, including global GR
            // buffers which PROMOTE_CTX maps without bInitialize.
            io.zero_vram(base, bytes)?;
        }
        Ok(buffer)
    }

    fn method_size(io: &mut impl Rpc) -> Result<u64, NvStatus> {
        let mut p = [0; 4];
        io.internal(0x2080_2a08, &mut p)?;
        let bytes = u64::from(get32(&p, 0));
        if bytes == 0 || bytes > 0x4_0000 {
            return Err(NvStatus::INVALID_DATA);
        }
        Ok(bytes)
    }

    pub(super) fn group_alloc(
        &mut self,
        io: &mut impl Rpc,
        client: u32,
        parent: u32,
        object: u32,
        p: &mut [u8],
    ) -> Result<(), NvStatus> {
        let args =
            NvChannelGroupAllocParams::from_bytes(p).map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        if args.h_object_error != 0
            || args.h_object_ecc_error != 0
            || args._reserved != 0
            || !matches!(args.engine_type, 0 | 1)
        {
            return Err(NvStatus::NOT_SUPPORTED);
        }
        if !self
            .spaces
            .iter()
            .any(|s| s.client == client && s.object == args.h_va_space && s.ready && !s.poisoned)
        {
            return Err(NvStatus::INVALID_OBJECT_HANDLE);
        }
        if self
            .engine
            .groups
            .iter()
            .any(|g| g.client == client && g.object == object)
        {
            return Err(NvStatus(nvd_uapi::NvStatus::INSERT_DUPLICATE_NAME.0));
        }
        self.engine
            .groups
            .try_reserve(1)
            .map_err(|_| NvStatus::INSUFFICIENT_RESOURCES)?;
        let size = Self::method_size(io)?;
        let method = [
            self.engine_buffer(io, client, size, PAGE, true)?,
            self.engine_buffer(io, client, size, PAGE, true)?,
        ];
        let at = self.engine.groups.len();
        self.engine.groups.push(Group {
            client,
            object,
            space: args.h_va_space,
            method,
            ready: false,
            context: None,
            scheduled: false,
        });
        io.alloc(client, parent, object, 0xa06c, p)?;
        let mut promote = [0; 0x58];
        for (i, b) in method.iter().enumerate() {
            let off = i * 32;
            put64(&mut promote, off, b.base);
            put64(&mut promote, off + 8, size);
            put64(&mut promote, off + 16, 1);
            put32(&mut promote, off + 24, 1);
        }
        put32(&mut promote, 0x50, 2);
        io.control(client, object, 0xa06c_010a, &mut promote)?;
        self.engine.groups[at].ready = true;
        Ok(())
    }

    pub(super) fn channel_alloc(
        &mut self,
        io: &mut impl Rpc,
        client: u32,
        parent: u32,
        object: u32,
        p: &mut [u8],
    ) -> Result<(), NvStatus> {
        let args = NvChannelAllocParams::from_bytes(p).map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        let group = *self
            .engine
            .groups
            .iter()
            .find(|g| g.client == client && g.object == parent && g.ready)
            .ok_or(NvStatus(nvd_uapi::NvStatus::INVALID_OBJECT_PARENT.0))?;
        // core/nv-core/src/rmapi/channel.rs::channel_alloc: a TSG-parented
        // channel must leave hVASpace zero; it inherits the group's VASpace.
        // A nonzero hVASpace is NV_ERR_INVALID_ARGUMENT in RM/GSP.
        if args.h_va_space != 0 {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        if args.flags != 0
            || args.h_context_share != 0
            || args.h_object_error != 0
            || args.h_object_ecc_error != 0
            || args.sub_device_id != 0
            || args.cid != 0
            || !matches!(args.engine_type, 0 | 1)
            || args.h_userd_memory[1..].iter().any(|v| *v != 0)
            || args.userd_offset[1..].iter().any(|v| *v != 0)
            || args.kernel_tail.iter().any(|v| *v != 0)
            || args.gp_fifo_entries < 32
            || args.gp_fifo_entries > 1024
            || !args.gp_fifo_entries.is_power_of_two()
            || args.gp_fifo_offset & 7 != 0
        {
            return Err(NvStatus::NOT_SUPPORTED);
        }
        let ring_bytes = u64::from(args.gp_fifo_entries) * 8;
        if !self.mappings.iter().any(|m| {
            m.client == client
                && m.space == group.space
                && m.object == args.h_object_buffer
                && args.gp_fifo_offset >= m.va
                && args
                    .gp_fifo_offset
                    .checked_add(ring_bytes)
                    .is_some_and(|end| end <= m.va + m.bytes)
        }) {
            return Err(NvStatus(nvd_uapi::NvStatus::INVALID_ADDRESS.0));
        }
        let userd = self.vram_range(client, args.h_userd_memory[0], args.userd_offset[0], 512)?;
        if userd & 0x1ff != 0 {
            return Err(NvStatus(nvd_uapi::NvStatus::INVALID_ADDRESS.0));
        }
        // Keep channels sorted by ChID, including unconfirmed constructors.
        // Find the first gap in one pass and reuse it only after confirmed FREE.
        let at = self
            .engine
            .channels
            .iter()
            .zip(USER_CHIDS)
            .take_while(|(channel, id)| channel.cid == *id)
            .count();
        let cid = USER_CHIDS.start + at as u32;
        if cid >= USER_CHIDS.end {
            return Err(NvStatus::INSUFFICIENT_RESOURCES);
        }
        self.engine
            .channels
            .try_reserve(1)
            .map_err(|_| NvStatus::INSUFFICIENT_RESOURCES)?;
        let inst = self.engine_buffer(io, client, PAGE, PAGE, false)?;
        for off in (0..512).step_by(4) {
            io.write32(userd + off, 0)?;
        }
        io.flush()?;
        self.engine.channels.insert(
            at,
            Channel {
                client,
                object,
                group: parent,
                cid,
                userd: args.h_userd_memory[0],
                ring: args.h_object_buffer,
                instance: inst,
                ready: false,
                compute: false,
            },
        );
        let l = CHANNEL_ALLOC_580;
        let mut wire = [0; NvChannelAllocParams::SIZE];
        wire[..l.user_end].copy_from_slice(&p[..l.user_end]);
        put32(
            &mut wire,
            0x14,
            (1 << 21) | (cid / 8) << 12 | (cid % 8) << 8,
        );
        put32(&mut wire, l.cid, 0);
        descriptor(&mut wire, l.instance_mem, inst, PAGE);
        descriptor(&mut wire, l.ramfc_mem, inst, 0x200);
        descriptor(
            &mut wire,
            l.userd_mem,
            Buffer {
                base: userd,
                bytes: 512,
                system: false,
            },
            512,
        );
        descriptor(
            &mut wire,
            l.mthdbuf_mem,
            group.method[0],
            Self::method_size(io)?,
        );
        put32(&mut wire, l.internal_flags, 0x14); // user privilege, no notifier, physical descriptors
        put32(&mut wire, l.process_id, io.process_id());
        io.alloc(client, parent, object, 0xc46f, &mut wire)?;
        self.engine.channels[at].ready = true;
        put32(p, l.cid, cid);
        Ok(())
    }

    pub(super) fn memory_in_use(&self, client: u32, object: u32) -> bool {
        self.engine
            .channels
            .iter()
            .any(|c| c.client == client && (c.userd == object || c.ring == object))
            || self
                .engine
                .groups
                .iter()
                .any(|g| g.client == client && g.space == object)
    }

    fn release_engine_vram(&mut self, client: u32, buffer: Buffer) -> Result<(), NvStatus> {
        let at = self
            .engine
            .owned
            .iter()
            .position(|entry| {
                entry.client == client
                    && !entry.buffer.system
                    && entry.buffer.base == buffer.base
                    && entry.buffer.bytes == buffer.bytes
            })
            .ok_or(NvStatus::INVALID_STATE)?;
        self.engine_heap
            .as_mut()
            .ok_or(NvStatus::INVALID_STATE)?
            .release(Span {
                base: buffer.base,
                bytes: buffer.bytes,
            })?;
        self.engine.owned.swap_remove(at);
        Ok(())
    }

    /// Called after confirmed RM FREE. Follow reference/nvdriver/src/nvidia/
    /// kernel/ga10x_objects.rs::{obj_free,chan_release,tsg_release,unmap_ctx_bufs}.
    /// Keep private physical backing until every PTE removal and invalidate
    /// succeeds. On failure the root still owns the buffers for final teardown.
    pub(super) fn retire_group(
        &mut self,
        io: &mut impl Rpc,
        client: u32,
        object: u32,
    ) -> Result<(), NvStatus> {
        let result = self.retire_group_inner(io, client, object);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn retire_group_inner(
        &mut self,
        io: &mut impl Rpc,
        client: u32,
        object: u32,
    ) -> Result<(), NvStatus> {
        for at in (0..self.engine.channels.len()).rev() {
            let channel = self.engine.channels[at];
            if channel.client == client && (channel.group == object || channel.object == object) {
                self.release_engine_vram(client, channel.instance)?;
                self.engine.channels.remove(at);
            }
        }
        let Some(at) = self
            .engine
            .groups
            .iter()
            .position(|g| g.client == client && g.object == object)
        else {
            return Ok(());
        };
        let group = self.engine.groups.swap_remove(at);
        if let Some(context) = group.context {
            let vas = self
                .spaces
                .iter_mut()
                .find(|s| s.client == client && s.object == group.space)
                .ok_or(NvStatus::INVALID_STATE)?;
            let heap = self.heap.as_mut().ok_or(NvStatus::INVALID_STATE)?;
            for (buffer, va) in context {
                if va == 0 {
                    return Err(NvStatus::INVALID_STATE);
                }
                vas.unmap(heap, io, va, buffer.bytes)?;
                vas.context_va.release(Span {
                    base: va,
                    bytes: buffer.bytes,
                })?;
            }
            for (buffer, _) in context {
                self.release_engine_vram(client, buffer)?;
            }
        }
        for method in group.method {
            let at = self
                .engine
                .owned
                .iter()
                .position(|owned| {
                    owned.client == client
                        && owned.buffer.system
                        && owned.buffer.base == method.base
                })
                .ok_or(NvStatus::INVALID_STATE)?;
            io.system_free(method.base)?;
            self.engine.owned.swap_remove(at);
        }
        Ok(())
    }

    pub(super) fn retire_engine(&mut self, io: &mut impl Rpc, client: u32) -> Result<(), NvStatus> {
        self.engine.channels.retain(|c| c.client != client);
        self.engine.groups.retain(|g| g.client != client);
        for at in (0..self.engine.owned.len()).rev() {
            if self.engine.owned[at].client != client {
                continue;
            }
            let b = self.engine.owned[at].buffer;
            if b.system {
                io.system_free(b.base)?;
            } else {
                self.engine_heap
                    .as_mut()
                    .ok_or(NvStatus::INVALID_STATE)?
                    .release(Span {
                        base: b.base,
                        bytes: b.bytes,
                    })?;
            }
            self.engine.owned.swap_remove(at);
        }
        Ok(())
    }

    fn gr_info(&mut self, io: &mut impl Rpc) -> Result<(), NvStatus> {
        if self.engine.info_ready {
            return Ok(());
        }
        let mut info = [0; 0x680];
        io.internal(0x2080_0a32, &mut info)?;
        let mut kgr = alloc::vec![0; 0xe80];
        io.internal(0x2080_0a2a, &mut kgr)?;
        let max_subctx = get32(&kgr, 0x164);
        let mut header = [0; 8];
        io.internal(0x2080_0a48, &mut header)?;
        if max_subctx > 64 {
            return Err(NvStatus::INVALID_DATA);
        }
        self.engine.context = [
            rounded(nv_core::gpu::ga10x_gsp::main_ctx_buffer_size(
                get32(&info, 0),
                max_subctx,
                header[0] != 0,
            ))?,
            rounded(u64::from(get32(&info, 9 * 8)))?,
            rounded(u64::from(get32(&info, 0x10 * 8)))?,
        ];
        // IDs from ga10x.rs::gr_buffer_info. FECS event (9) must be sysmem;
        // the other global buffers are VRAM. Zero sizes mean absent buffers.
        for (id, index) in [
            (3, 0x11),
            (4, 0x12),
            (5, 0x13),
            (6, 0x14),
            (9, 0x17),
            (10, 0x18),
            (11, 0x18),
        ] {
            let size = u64::from(get32(&info, index * 8));
            if size == 0 || self.engine.global[id].base != 0 {
                continue;
            }
            let align = u64::from(get32(&info, index * 8 + 4)).max(PAGE);
            self.engine.global[id] = self.engine_buffer(io, 0, size, align, id == 9)?;
        }
        #[cfg(not(test))]
        crate::ffi::log(format_args!(
            "GR private bytes per TSG main={} PM={} patch={}, shared VRAM={} FECS DMA={}",
            self.engine.context[0],
            self.engine.context[1],
            self.engine.context[2],
            self.engine
                .global
                .iter()
                .filter(|b| !b.system)
                .map(|b| b.bytes)
                .sum::<u64>(),
            self.engine.global[9].bytes,
        ));
        self.engine.info_ready = true;
        Ok(())
    }

    fn ctx_map(
        &mut self,
        io: &mut impl Rpc,
        client: u32,
        space: u32,
        buffer: Buffer,
        id: usize,
    ) -> Result<u64, NvStatus> {
        // Same reserved 960 GiB..1020 GiB region as ga10x_objects.rs. Align
        // attribute CB virtual addresses to their size (kgraphicsMapCtxBuffer).
        let alignment = buffer
            .bytes
            .checked_next_power_of_two()
            .ok_or(NvStatus(nvd_uapi::NvStatus::INVALID_LIMIT.0))?;
        let vas = self
            .spaces
            .iter_mut()
            .find(|s| s.client == client && s.object == space)
            .ok_or(NvStatus::INVALID_OBJECT_HANDLE)?;
        if id >= 3 && vas.global_va[id] != 0 {
            return Ok(vas.global_va[id]);
        }
        let va = vas.context_va.allocate(buffer.bytes, alignment)?.base;
        let mut pages = Vec::new();
        if buffer.system {
            pages
                .try_reserve_exact((buffer.bytes / PAGE) as usize)
                .map_err(|_| NvStatus::INSUFFICIENT_RESOURCES)?;
            for off in (0..buffer.bytes).step_by(PAGE as usize) {
                pages.push(buffer.base + off);
            }
        }
        vas.map_protected(
            self.heap.as_mut().ok_or(NvStatus::INVALID_STATE)?,
            io,
            va,
            &pages,
            if buffer.system {
                None
            } else {
                Some(buffer.base)
            },
            buffer.bytes,
            true,
            matches!(id, 9 | 10 | 11),
        )?;
        if id >= 3 {
            vas.global_va[id] = va;
        }
        Ok(va)
    }

    fn promote_gr(
        &mut self,
        io: &mut impl Rpc,
        client: u32,
        sub: u32,
        channel: u32,
        space: u32,
        privileged: bool,
        initialize_global: bool,
        include_pm: bool,
    ) -> Result<[(Buffer, u64); 3], NvStatus> {
        let mut context = [(Buffer::default(), 0); 3];
        let mut p = [0; 0x230];
        put32(&mut p, 0, 1);
        put32(&mut p, 0x0c, client);
        put32(&mut p, 0x10, channel);
        let mut n = 0;
        for id in [0usize, 1, 2, 3, 4, 5, 6, 9, 10, 11] {
            if id == 1 && !include_pm {
                continue;
            }
            let b = if id < 3 {
                self.engine_buffer(io, client, self.engine.context[id], PAGE, false)?
            } else {
                self.engine.global[id]
            };
            if b.base == 0 {
                continue;
            }
            let mapped = if privileged { id != 10 } else { id != 11 };
            let init = id < 3 || (initialize_global && matches!(id, 9 | 10 | 11));
            if !mapped && !init {
                continue;
            }
            let va = if mapped {
                self.ctx_map(io, client, space, b, id)?
            } else {
                0
            };
            if id < 3 {
                context[id] = (b, va);
            }
            let off = 0x30 + n * 0x20;
            if init {
                put64(&mut p, off, b.base);
                put64(&mut p, off + 0x10, b.bytes);
                put32(&mut p, off + 0x18, if b.system { 5 } else { 4 });
                p[off + 0x1e] = 1;
            }
            put64(&mut p, off + 8, va);
            p[off + 0x1c..off + 0x1e].copy_from_slice(&(id as u16).to_le_bytes());
            p[off + 0x1f] = u8::from(!mapped);
            n += 1;
        }
        io.flush()?;
        put32(&mut p, 0x28, n as u32);
        io.control(client, sub, 0x2080_012b, &mut p)?;
        Ok(context)
    }

    fn golden(&mut self, io: &mut impl Rpc) -> Result<(), NvStatus> {
        if self.engine.golden_done {
            return Ok(());
        }
        self.gr_info(io)?;
        let client = self.open(io)?;
        let result = self.golden_inner(io, client);
        // Root FREE is the only retirement boundary on both success and failure.
        // Its failure poisons the manager and retains every buffer/CID.
        let cleanup = self.free(io, client, 0, client);
        if cleanup.is_err() {
            self.poisoned = true;
        }
        result.and(cleanup)?;
        self.engine.golden_done = true;
        Ok(())
    }

    fn golden_inner(&mut self, io: &mut impl Rpc, client: u32) -> Result<(), NvStatus> {
        io.alloc(client, client, GOLD_DEVICE, 0x80, &mut [0; 56])?;
        io.alloc(client, GOLD_DEVICE, GOLD_SUB, 0x2080, &mut [0; 4])?;
        let mut vas = [0; NvVaspaceAllocParams::SIZE];
        NvVaspaceAllocParams {
            va_size: 1 << 40,
            big_page_size: 65536,
            ..Default::default()
        }
        .to_bytes(&mut vas)
        .map_err(|_| NvStatus::INVALID_DATA)?;
        self.allocate(io, client, GOLD_DEVICE, GOLD_VAS, 0x90f1, &mut vas)?;
        let inst = self.engine_buffer(io, client, PAGE, PAGE, false)?;
        let userd = self.engine_buffer(io, client, PAGE, PAGE, false)?;
        let msize = Self::method_size(io)?;
        let method = self.engine_buffer(io, client, msize, PAGE, true)?;
        // ChID 1 is reserved for the privileged internal golden channel; user
        // channels begin at 8. GSP creates its implicit physical group.
        let l = CHANNEL_ALLOC_580;
        let mut p = [0; NvChannelAllocParams::SIZE];
        put32(&mut p, 0x10, 32);
        put32(&mut p, 0x14, (1 << 21) | (1 << 8) | (1 << 5));
        put32(&mut p, 0x1c, GOLD_VAS);
        put32(&mut p, l.engine_type, 1);
        descriptor(&mut p, l.instance_mem, inst, PAGE);
        descriptor(&mut p, l.ramfc_mem, inst, 0x200);
        descriptor(&mut p, l.userd_mem, userd, 0x200);
        descriptor(&mut p, l.mthdbuf_mem, method, msize);
        put32(&mut p, l.h_phys_channel_group, GOLD_GROUP);
        put32(&mut p, l.internal_flags, 0x16);
        put32(&mut p, l.process_id, io.process_id());
        io.alloc(client, GOLD_DEVICE, GOLD_CHAN, 0xc46f, &mut p)?;
        self.promote_gr(io, client, GOLD_SUB, GOLD_CHAN, GOLD_VAS, true, true, false)?;
        io.alloc(client, GOLD_CHAN, 0xbaba_0046, 0xc597, &mut [])
    }

    pub(super) fn engine_object(
        &mut self,
        io: &mut impl Rpc,
        client: u32,
        parent: u32,
        object: u32,
        class: u32,
        p: &mut [u8],
    ) -> Result<(), NvStatus> {
        if !p.is_empty() {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let at = self
            .engine
            .channels
            .iter()
            .position(|c| c.client == client && c.object == parent && c.ready)
            .ok_or(NvStatus(nvd_uapi::NvStatus::INVALID_OBJECT_PARENT.0))?;
        let channel = self.engine.channels[at];
        let group_at = self
            .engine
            .groups
            .iter()
            .position(|g| g.client == client && g.object == channel.group && g.ready)
            .ok_or(NvStatus::INVALID_STATE)?;
        if class != 0xc5b5 {
            self.golden(io)?;
            if self.engine.groups[group_at].context.is_none() {
                // Subdevice belongs to this private client (recorded at allocation).
                let sub = self
                    .subdevices
                    .iter()
                    .find(|s| s.0 == client)
                    .ok_or(NvStatus::INVALID_STATE)?
                    .1;
                let context = self.promote_gr(
                    io,
                    client,
                    sub,
                    parent,
                    self.engine.groups[group_at].space,
                    false,
                    false,
                    true,
                )?;
                self.engine.groups[group_at].context = Some(context);
            }
        }
        io.alloc(client, parent, object, class, p)?;
        if class == 0xc5c0 {
            self.engine.channels[at].compute = true;
        }
        Ok(())
    }

    pub(crate) fn channel_control(
        &mut self,
        io: &mut impl Rpc,
        client: u32,
        object: u32,
        cmd: u32,
        p: &mut [u8],
    ) -> Result<(), NvStatus> {
        if self.poisoned || !self.roots.contains(&client) {
            return Err(NvStatus::INVALID_STATE);
        }
        match cmd {
            0xa06c_0101 => {
                if p.len() != 3 || p[0] > 1 || p[1] != 0 || p[2] != 0 {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                let at = self
                    .engine
                    .groups
                    .iter()
                    .position(|g| g.client == client && g.object == object && g.ready)
                    .ok_or(NvStatus::INVALID_OBJECT_HANDLE)?;
                if p[0] != 0
                    && !self
                        .engine
                        .channels
                        .iter()
                        .any(|c| c.client == client && c.group == object && c.ready && c.compute)
                {
                    return Err(NvStatus::INVALID_STATE);
                }
                io.control(client, object, cmd, p)?;
                self.engine.groups[at].scheduled = p[0] != 0;
                Ok(())
            }
            0xc36f_0108 => {
                if p.len() != 4 {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                let c = self
                    .engine
                    .channels
                    .iter()
                    .find(|c| c.client == client && c.object == object && c.ready)
                    .ok_or(NvStatus::INVALID_OBJECT_HANDLE)?;
                // Runlist comes from GSP's device table; never substitute CID
                // for a missing token. RM_ENGINE_TYPE_GR0 = 1 on TU106.
                let cid = c.cid;
                let mut table = alloc::vec![0; 0xc + 32 * 100];
                let mut base = 0u32;
                for _ in 0..4 {
                    table.fill(0);
                    put32(&mut table, 0, base);
                    io.internal(0x2080_1112, &mut table)?;
                    let n = get32(&table, 4);
                    if n > 32 {
                        return Err(NvStatus::INVALID_DATA);
                    }
                    for i in 0..n as usize {
                        let off = 0xc + i * 100;
                        if get32(&table, off + 8) == 1 {
                            let runlist = get32(&table, off + 12);
                            if runlist > 0x7f {
                                return Err(NvStatus::INVALID_DATA);
                            }
                            put32(p, 0, runlist << 16 | cid);
                            return Ok(());
                        }
                    }
                    if table[8] == 0 || n == 0 {
                        break;
                    }
                    base = base.checked_add(n).ok_or(NvStatus::INVALID_DATA)?;
                }
                Err(NvStatus::NOT_SUPPORTED)
            }
            _ => Err(NvStatus::NOT_SUPPORTED),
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
        allocs: Vec<(u32, u32, u32, Vec<u8>)>,
        controls: Vec<(u32, u32, u32, Vec<u8>)>,
        system: Vec<(u64, u64)>,
        serial: u64,
        fail_control: u32,
        fail_free: bool,
        fail_system_free: bool,
        fail_invalidate: bool,
        system_limit: usize,
        missing_runlist: bool,
    }
    impl VmIo for Io {
        fn read32(&mut self, at: u64) -> Result<u32, NvStatus> {
            Ok(*self.words.get(&at).unwrap_or(&0))
        }
        fn write32(&mut self, at: u64, value: u32) -> Result<(), NvStatus> {
            if value == 0 {
                self.words.remove(&at);
            } else {
                self.words.insert(at, value);
            }
            Ok(())
        }
        fn flush(&mut self) -> Result<(), NvStatus> {
            Ok(())
        }
        fn invalidate(&mut self, _: u64) -> Result<(), NvStatus> {
            if self.fail_invalidate {
                return Err(NvStatus::INVALID_STATE);
            }
            Ok(())
        }
        fn copy_server(&mut self, _: u32, _: u32, _: &mut [u8]) -> Result<(), NvStatus> {
            Ok(())
        }
    }
    impl Rpc for Io {
        fn zero_vram(&mut self, base: u64, bytes: u64) -> Result<(), NvStatus> {
            // Unwritten mock words read as zero. Keep large GR allocations sparse.
            self.words.retain(|&at, _| at < base || at >= base + bytes);
            Ok(())
        }
        fn alloc(&mut self, c: u32, _: u32, o: u32, k: u32, p: &mut [u8]) -> Result<(), NvStatus> {
            self.allocs.push((c, o, k, p.to_vec()));
            Ok(())
        }
        fn free(&mut self, _: u32, _: u32, _: u32) -> Result<(), NvStatus> {
            if self.fail_free {
                Err(NvStatus::INVALID_STATE)
            } else {
                Ok(())
            }
        }
        fn control(&mut self, c: u32, o: u32, k: u32, p: &mut [u8]) -> Result<(), NvStatus> {
            self.controls.push((c, o, k, p.to_vec()));
            if self.fail_control == k {
                Err(NvStatus::INVALID_STATE)
            } else {
                Ok(())
            }
        }
        fn internal(&mut self, cmd: u32, p: &mut [u8]) -> Result<(), NvStatus> {
            match cmd {
                0x2080_2a08 => put32(p, 0, 0x2000),
                0x2080_0a32 => {
                    assert_eq!(p.len(), 0x680);
                    for index in [0, 9, 0x10, 0x11, 0x12, 0x13, 0x14, 0x17, 0x18] {
                        put32(p, index * 8, 0x1000);
                        put32(p, index * 8 + 4, 0x1000);
                    }
                }
                0x2080_0a2a => {
                    assert_eq!(p.len(), 0xe80);
                    put32(p, 0x164, 8);
                }
                0x2080_0a48 => {
                    assert_eq!(p.len(), 8);
                    p[0] = 1;
                }
                0x2080_1112 => {
                    assert_eq!(p.len(), 0xc + 32 * 100);
                    if !self.missing_runlist {
                        put32(p, 4, 1);
                        put32(p, 0xc + 8, 1);
                        put32(p, 0xc + 12, 7);
                    }
                }
                _ => panic!("unexpected internal control {cmd:x}"),
            }
            Ok(())
        }
        fn system_alloc(&mut self, bytes: u64) -> Result<u64, NvStatus> {
            if self.system_limit != 0 && self.system.len() >= self.system_limit {
                return Err(NvStatus::INSUFFICIENT_RESOURCES);
            }
            self.serial += 1;
            let pa = 0x20_0000_0000 + self.serial * 0x10_0000;
            self.system.push((pa, bytes));
            Ok(pa)
        }
        fn system_free(&mut self, pa: u64) -> Result<(), NvStatus> {
            if self.fail_system_free {
                return Err(NvStatus::INVALID_STATE);
            }
            let at = self.system.iter().position(|b| b.0 == pa).unwrap();
            self.system.swap_remove(at);
            Ok(())
        }
    }
    fn encode<T: WireStruct>(v: T) -> Vec<u8> {
        let mut p = alloc::vec![0; T::SIZE];
        v.to_bytes(&mut p).unwrap();
        p
    }
    fn setup() -> (State, Io, u32, Vec<u8>) {
        let mut state = State::default();
        let mut info = StaticInfo {
            heap_base: 16 << 20,
            heap_limit: (256 << 20) - 1,
            fb_length: 256 << 20,
            ..Default::default()
        };
        state.reserve(&mut info, 64 << 20).unwrap();
        let mut io = Io::default();
        let (c, args) = open_client(&mut state, &mut io);
        (state, io, c, args)
    }
    fn open_client(state: &mut State, io: &mut Io) -> (u32, Vec<u8>) {
        let c = state.open(io).unwrap();
        state.allocate(io, c, c, 2, 0x80, &mut [0; 56]).unwrap();
        state.allocate(io, c, 2, 3, 0x2080, &mut [0; 4]).unwrap();
        let mut vas = encode(NvVaspaceAllocParams {
            va_size: 1 << 40,
            big_page_size: 65536,
            ..Default::default()
        });
        state.allocate(io, c, 2, 4, 0x90f1, &mut vas).unwrap();
        let mut userd = encode(NvMemoryAllocParams {
            owner: c,
            size: PAGE,
            alignment: PAGE,
            attr: mem_attr::PHYSICALITY_CONTIGUOUS | mem_attr::COHERENCY_WRITE_COMBINE,
            ..Default::default()
        });
        state.allocate(io, c, 2, 5, 0x40, &mut userd).unwrap();
        let va = state
            .map(io, c, 4, 6, 0, 0, PAGE * 2, &[0x3000_0000, 0x3000_1000])
            .unwrap();
        let mut args = NvChannelAllocParams {
            h_object_buffer: 6,
            gp_fifo_offset: va,
            gp_fifo_entries: 1024,
            ..Default::default()
        };
        args.h_userd_memory[0] = 5;
        (c, encode(args))
    }
    fn group(state: &mut State, io: &mut Io, c: u32) {
        let mut p = encode(NvChannelGroupAllocParams {
            h_va_space: 4,
            engine_type: 1,
            ..Default::default()
        });
        state.allocate(io, c, 2, 7, 0xa06c, &mut p).unwrap();
    }

    #[test]
    fn desktop_clients_hold_independent_scheduled_groups_and_reuse_ids() {
        let mut s = State::default();
        let mut io = Io::default();
        let mut info = StaticInfo {
            heap_base: 16 << 20,
            heap_limit: (5 << 30) - 1,
            fb_length: 6 << 30,
            ..Default::default()
        };
        s.reserve(&mut info, 256 << 20).unwrap();
        s.gr_info(&mut io).unwrap();
        // Turing sizing fixture from ga10x_objects.rs::ctx_sizes_for_family.
        s.engine.context = [0x18_0000, 0x1_0000, 0x5000];
        let mut clients = Vec::new();
        for index in 0..129 {
            let (c, mut channel) = open_client(&mut s, &mut io);
            clients.push(c);
            group(&mut s, &mut io, c);
            s.allocate(&mut io, c, 7, 8, 0xc46f, &mut channel).unwrap();
            assert_eq!(get32(&channel, CHANNEL_ALLOC_580.cid), 8 + index);
            s.allocate(&mut io, c, 8, 9, 0xc5c0, &mut []).unwrap();
            s.channel_control(&mut io, c, 7, 0xa06c_0101, &mut [1, 0, 0])
                .unwrap();
        }
        assert_eq!(s.spaces.len(), clients.len());
        assert_eq!(s.engine.groups.len(), clients.len());
        assert!(
            s.engine
                .groups
                .iter()
                .all(|g| g.scheduled && g.context.is_some())
        );
        assert_eq!(io.system.len(), 2 * clients.len() + 1);
        s.free(&mut io, clients[12], 0, clients[12]).unwrap();
        let (c, mut channel) = open_client(&mut s, &mut io);
        clients[12] = c;
        group(&mut s, &mut io, c);
        s.allocate(&mut io, c, 7, 8, 0xc46f, &mut channel).unwrap();
        assert_eq!(get32(&channel, CHANNEL_ALLOC_580.cid), 20);
        for c in clients {
            s.free(&mut io, c, 0, c).unwrap();
        }
        assert!(s.engine.groups.is_empty() && s.engine.channels.is_empty());
        assert!(s.spaces.is_empty() && s.engine.owned.iter().all(|o| o.client == 0));
        assert_eq!(io.system.len(), 1);
    }

    #[test]
    fn exhausted_chids_reject_before_allocating_or_calling_gsp() {
        let (mut s, mut io, c, channel) = setup();
        group(&mut s, &mut io, c);
        s.allocate(&mut io, c, 7, 8, 0xc46f, &mut channel.clone())
            .unwrap();
        // Model occupied IDs without constructing thousands of fake VRAM blocks.
        let first = s.engine.channels[0];
        s.engine
            .channels
            .extend(USER_CHIDS.skip(1).map(|cid| Channel {
                cid,
                object: cid,
                ..first
            }));
        let before = (s.engine.owned.len(), io.allocs.len());
        assert_eq!(
            s.allocate(&mut io, c, 7, 4096, 0xc46f, &mut channel.clone()),
            Err(NvStatus::INSUFFICIENT_RESOURCES)
        );
        assert_eq!((s.engine.owned.len(), io.allocs.len()), before);
        s.engine.channels.pop();
        let mut last = channel;
        s.allocate(&mut io, c, 7, 4096, 0xc46f, &mut last).unwrap();
        assert_eq!(get32(&last, CHANNEL_ALLOC_580.cid), 4095);
    }

    #[test]
    fn gr_channel_uses_kernel_descriptors_golden_first_and_real_runlist_token() {
        let (mut s, mut io, c, mut channel) = setup();
        group(&mut s, &mut io, c);
        s.allocate(&mut io, c, 7, 8, 0xc46f, &mut channel).unwrap();
        assert_eq!(get32(&channel, 0x84), 8);
        let wire = &io
            .allocs
            .iter()
            .find(|a| a.0 == c && a.2 == 0xc46f)
            .unwrap()
            .3;
        assert_eq!(
            get32(wire, 0x1c),
            0,
            "TSG channels inherit the group's VASpace"
        );
        // Independent ABI expectations: instance/USERD/RAMFC/method apertures.
        assert_eq!(
            (
                get32(wire, 0xa0),
                get32(wire, 0xb8),
                get32(wire, 0xd0),
                get32(wire, 0xe8)
            ),
            (2, 2, 2, 1)
        );
        assert_eq!(
            get32(wire, 0x14) & (1 << 5),
            0,
            "user cannot create a privileged channel"
        );
        assert!(s.free(&mut io, c, 2, 5).is_err());
        let ring_va = s.mappings[0].va;
        assert!(s.unmap(&mut io, c, 4, 6, ring_va, PAGE * 2).is_err());
        assert!(
            s.channel_control(&mut io, c, 7, 0xa06c_0101, &mut [1, 0, 0])
                .is_err()
        );
        s.allocate(&mut io, c, 8, 9, 0xc5c0, &mut []).unwrap();
        let golden = io.allocs.iter().position(|a| a.2 == 0xc597).unwrap();
        let compute = io.allocs.iter().position(|a| a.2 == 0xc5c0).unwrap();
        assert!(golden < compute && s.engine.golden_done);
        assert_eq!(
            s.engine.context[0],
            9 * PAGE,
            "queried subcontext headers are included"
        );
        let promotes: Vec<_> = io.controls.iter().filter(|a| a.2 == 0x2080_012b).collect();
        assert_eq!(promotes.len(), 2);
        assert_eq!(promotes[0].0 == c, false);
        assert_eq!(promotes[1].0, c);
        assert!(
            io.words.values().any(|v| v & 0x61 == 0x61),
            "context leaf must have valid/privilege/read-only bits"
        );
        s.allocate(&mut io, c, 8, 10, 0xc5b5, &mut []).unwrap();
        s.channel_control(&mut io, c, 7, 0xa06c_0101, &mut [1, 0, 0])
            .unwrap();
        let mut token = [0; 4];
        s.channel_control(&mut io, c, 8, 0xc36f_0108, &mut token)
            .unwrap();
        assert_eq!(get32(&token, 0), 0x70008);
        io.missing_runlist = true;
        assert!(
            s.channel_control(&mut io, c, 8, 0xc36f_0108, &mut token)
                .is_err()
        );
        s.free(&mut io, c, 2, 7).unwrap();
        assert!(s.engine.owned.iter().all(|b| b.client != c));
        assert_eq!(
            io.system.len(),
            1,
            "only global FECS DMA remains after TSG FREE"
        );
        s.unmap(&mut io, c, 4, 6, ring_va, PAGE * 2).unwrap();
        s.free(&mut io, c, 2, 5).unwrap();
        s.free(&mut io, c, 0, c).unwrap();
        assert!(s.engine.owned.iter().all(|b| b.client == 0));
        assert_eq!(io.system.len(), 1, "only global FECS DMA persists");
    }

    #[test]
    fn failed_promotion_keeps_dma_and_refuses_schedule_until_root_teardown() {
        let (mut s, mut io, c, _) = setup();
        io.fail_control = 0xa06c_010a;
        let mut p = encode(NvChannelGroupAllocParams {
            h_va_space: 4,
            ..Default::default()
        });
        assert!(s.allocate(&mut io, c, 2, 7, 0xa06c, &mut p).is_err());
        assert_eq!(io.system.len(), 2);
        assert!(
            s.channel_control(&mut io, c, 7, 0xa06c_0101, &mut [1, 0, 0])
                .is_err()
        );
        io.fail_free = true;
        assert!(s.free(&mut io, c, 0, c).is_err());
        assert_eq!(io.system.len(), 2);
        assert!(s.open(&mut io).is_err());
        io.fail_free = false;
        s.free(&mut io, c, 0, c).unwrap();
        assert!(io.system.is_empty());
    }

    #[test]
    fn sequential_queues_reuse_tsg_dma_slots_after_confirmed_free() {
        let (mut s, mut io, c, channel) = setup();
        // Two TSG buffers, the temporary golden buffer and global FECS DMA.
        // The old root-only retention exhausts this pool on the second queue.
        io.system_limit = 4;
        let mut first_context = None;
        for _ in 0..64 {
            group(&mut s, &mut io, c);
            s.allocate(&mut io, c, 7, 8, 0xc46f, &mut channel.clone())
                .unwrap();
            s.allocate(&mut io, c, 8, 9, 0xc5c0, &mut []).unwrap();
            s.channel_control(&mut io, c, 7, 0xa06c_0101, &mut [1, 0, 0])
                .unwrap();
            assert_eq!(io.system.len(), 3);
            let context = s.engine.groups[0]
                .context
                .unwrap()
                .map(|(buf, va)| (buf.base, va));
            assert_eq!(*first_context.get_or_insert(context), context);
            s.free(&mut io, c, 2, 7).unwrap();
            assert_eq!(io.system.len(), 1);
            assert!(s.engine.groups.is_empty() && s.engine.channels.is_empty());
            assert!(s.engine.owned.iter().all(|b| b.client != c));
        }
        s.free(&mut io, c, 0, c).unwrap();
        assert_eq!(io.system.len(), 1);
    }

    #[test]
    fn simultaneous_groups_keep_disjoint_contexts_and_share_global_mappings() {
        let (mut s, mut io, c, channel) = setup();
        let create = |s: &mut State, io: &mut Io, group: u32| {
            let mut params = encode(NvChannelGroupAllocParams {
                h_va_space: 4,
                engine_type: 1,
                ..Default::default()
            });
            s.allocate(io, c, 2, group, 0xa06c, &mut params).unwrap();
            s.allocate(io, c, group, group + 1, 0xc46f, &mut channel.clone())
                .unwrap();
            s.allocate(io, c, group + 1, group + 2, 0xc5c0, &mut [])
                .unwrap();
            s.engine
                .groups
                .last()
                .unwrap()
                .context
                .unwrap()
                .map(|(b, va)| (b.base, va))
        };
        let first = create(&mut s, &mut io, 7);
        let global = s.spaces[0].global_va;
        assert_ne!(global[9], 0);
        let second = create(&mut s, &mut io, 10);
        assert_eq!(global, s.spaces[0].global_va);
        for (base, va) in second {
            assert!(first.iter().all(|&(p, v)| base != p && va != v));
        }
        s.free(&mut io, c, 2, 7).unwrap();
        assert_eq!(create(&mut s, &mut io, 13), first);
        assert_eq!(
            s.engine.groups[0]
                .context
                .unwrap()
                .map(|(b, va)| (b.base, va)),
            second
        );
        assert_eq!(global, s.spaces[0].global_va);
        s.free(&mut io, c, 2, 10).unwrap();
        s.free(&mut io, c, 2, 13).unwrap();
        assert!(s.engine.owned.iter().all(|b| b.client == 0));
    }

    #[test]
    fn failed_context_invalidate_retains_private_vram_until_root_free() {
        let (mut s, mut io, c, mut channel) = setup();
        group(&mut s, &mut io, c);
        s.allocate(&mut io, c, 7, 8, 0xc46f, &mut channel).unwrap();
        s.allocate(&mut io, c, 8, 9, 0xc5c0, &mut []).unwrap();
        io.fail_invalidate = true;
        assert!(s.free(&mut io, c, 2, 7).is_err());
        assert!(s.poisoned && !s.ready());
        assert_eq!(
            s.engine
                .owned
                .iter()
                .filter(|b| b.client == c && !b.buffer.system)
                .count(),
            3
        );
        io.fail_invalidate = false;
        s.free(&mut io, c, 0, c).unwrap();
        assert!(s.engine.owned.iter().all(|b| b.client == 0));
    }

    #[test]
    fn failed_tsg_free_keeps_method_dma_and_allocator_failure_retains_ownership() {
        let (mut s, mut io, c, _) = setup();
        group(&mut s, &mut io, c);
        let addresses: Vec<_> = io.system.iter().map(|b| b.0).collect();
        io.fail_free = true;
        assert!(s.free(&mut io, c, 2, 7).is_err());
        assert_eq!(io.system.iter().map(|b| b.0).collect::<Vec<_>>(), addresses);
        assert_eq!(s.engine.groups.len(), 1);
        io.fail_free = false;
        io.fail_system_free = true;
        assert!(s.free(&mut io, c, 2, 7).is_err());
        assert!(s.poisoned);
        assert_eq!(io.system.len(), 2);
        assert_eq!(s.engine.owned.iter().filter(|b| b.client == c).count(), 2);
        io.fail_system_free = false;
        s.free(&mut io, c, 0, c).unwrap();
        assert!(io.system.is_empty());
    }

    #[test]
    fn untrusted_channel_tail_and_foreign_or_unmapped_memory_never_reach_gsp() {
        let (mut s, mut io, c, channel) = setup();
        group(&mut s, &mut io, c);
        let before = io.allocs.len();
        for (at, value) in [
            (0x90, 1),
            (0x14, 1 << 5),
            (0x20, 0xffff),
            (0x1c, 99),
            (0x10, 2048),
            (0x40, 1),
        ] {
            let mut bad = channel.clone();
            put32(&mut bad, at, value);
            assert!(s.allocate(&mut io, c, 7, 8, 0xc46f, &mut bad).is_err());
        }
        assert_eq!(before, io.allocs.len());
        assert!(
            s.map(&mut io, c, 4, 6, 0, CONTEXT_VA_START, PAGE, &[0x3000_0000])
                .is_err()
        );
    }
}
