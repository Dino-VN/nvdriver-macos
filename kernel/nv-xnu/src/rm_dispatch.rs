//! Shared RM wire ABI and per-connection resource ownership.

use alloc::vec::Vec;
use nv_core::gpu::ga10x_gsp::{GSP_PAGE, StaticInfo};
use nv_core::gpu::hwmon_telemetry::is_permanent_unsupported_rm_status;
use nv_core::hardware;
use nv_core::rmapi::server::{CLIENT_HANDLE_BASE, RESOURCE_HANDLE_BASE};
use nv_core::rmapi::{memory, node::MAX_PARAMS};
use nvd_uapi::*;

use crate::hal_pci::{PciInfo as PciHalInfo, Probe};

const MAX_OBJECTS: usize = 256;
const MAX_MAPPINGS: usize = 256;
const MAX_EVENTS: usize = 256;
const MAX_SYSTEM_BYTES: u64 = 2048 << 20;

#[derive(Debug, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum CallError {
    BadArgument = 1,
    NoSpace = 2,
    Unsupported = 3,
}

#[derive(Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub(crate) struct CallLayout {
    pub header_bytes: usize,
    pub response_bytes: usize,
    pub params_bytes: usize,
    pub params_address: u64,
}

pub(crate) fn plan(
    selector: NvdSelector,
    input: &[u8],
    scalars: &[u64],
    output_capacity: usize,
    scalar_capacity: usize,
) -> Result<CallLayout, CallError> {
    use NvdSelector::*;

    if input.len() > IOKIT_MAX_INLINE_STRUCT || output_capacity > IOKIT_MAX_INLINE_STRUCT {
        return Err(CallError::BadArgument);
    }

    let (header_bytes, mut response_bytes, params_bytes, params) = match selector {
        OpenClient => (0, CardInfo::SIZE, 0, 0),
        NegotiateVersion => (RmApiVersion::SIZE, RmApiVersion::SIZE, 0, 0),
        RmAlloc => {
            let header: nvd_uapi::RmAlloc = read_prefix(input)?;
            if !matches!(scalars, [] | [0]) {
                return Err(CallError::BadArgument);
            }
            (
                nvd_uapi::RmAlloc::SIZE,
                nvd_uapi::RmAlloc::SIZE,
                header.params_size as usize,
                header.params,
            )
        }
        RmControl => {
            let header: nvd_uapi::RmControl = read_prefix(input)?;
            if !scalars.is_empty() && scalars != [u64::from(header.params_size), 0] {
                return Err(CallError::BadArgument);
            }
            (
                nvd_uapi::RmControl::SIZE,
                nvd_uapi::RmControl::SIZE,
                header.params_size as usize,
                header.params,
            )
        }
        RmFree => fixed::<nvd_uapi::RmFree>(),
        RmMapMemory => fixed::<nvd_uapi::RmMapMemory>(),
        RmUnmapMemory => fixed::<nvd_uapi::RmUnmapMemory>(),
        RmMapMemoryDma => fixed::<nvd_uapi::RmMapMemoryDma>(),
        RmUnmapMemoryDma => fixed::<nvd_uapi::RmUnmapMemoryDma>(),
        RmDupObject => fixed::<nvd_uapi::RmDupObject>(),
        RmShareObject => fixed::<nvd_uapi::RmShareObject>(),
        AllocOsEvent => fixed::<nvd_uapi::AllocOsEvent>(),
        FreeOsEvent => fixed::<nvd_uapi::FreeOsEvent>(),
        RmGetEventData => fixed::<nvd_uapi::RmGetEventData>(),
        StageFirmware => return Err(CallError::Unsupported),
    };
    if (!matches!(selector, RmAlloc | RmControl) && !scalars.is_empty())
        || scalar_capacity != if selector == RmMapMemory { 4 } else { 0 }
        || params_bytes > MAX_PARAMS
    {
        return Err(CallError::BadArgument);
    }
    let total = header_bytes + params_bytes;
    let params_address = if total <= IOKIT_MAX_INLINE_STRUCT {
        if input.len() != total {
            return Err(CallError::BadArgument);
        }
        response_bytes += params_bytes;
        0
    } else {
        if input.len() != header_bytes
            || params == 0
            || params.checked_add(params_bytes as u64).is_none()
        {
            return Err(CallError::BadArgument);
        }
        params
    };
    if output_capacity < response_bytes {
        return Err(CallError::NoSpace);
    }
    Ok(CallLayout {
        header_bytes,
        response_bytes,
        params_bytes,
        params_address,
    })
}

const fn fixed<T: WireStruct>() -> (usize, usize, usize, u64) {
    (T::SIZE, T::SIZE, 0, 0)
}

fn read_prefix<T: WireStruct>(bytes: &[u8]) -> Result<T, CallError> {
    read(bytes.get(..T::SIZE).ok_or(CallError::BadArgument)?)
}

fn read<T: WireStruct>(bytes: &[u8]) -> Result<T, CallError> {
    T::from_bytes(bytes).map_err(|_| CallError::BadArgument)
}

fn write(value: impl WireStruct, bytes: &mut [u8]) -> Result<(), CallError> {
    value.to_bytes(bytes).map_err(|_| CallError::BadArgument)
}

fn params_read<T: WireStruct>(bytes: &[u8]) -> Result<T, NvStatus> {
    read(bytes).map_err(|_| NvStatus::INVALID_PARAM_STRUCT)
}

fn params_write(value: impl WireStruct, bytes: &mut [u8]) -> Result<(), NvStatus> {
    write(value, bytes).map_err(|_| NvStatus::INVALID_PARAM_STRUCT)
}

fn raw_status(result: Result<(), NvStatus>) -> u32 {
    result.err().unwrap_or(NvStatus::OK).0
}

#[derive(Clone, Copy)]
pub(crate) struct Inventory {
    pub card: CardInfo,
    pub probe: Probe,
    pub gsp: Option<StaticInfo>,
}

impl Inventory {
    pub fn new(probe: Probe, pci: &PciHalInfo) -> Self {
        let pci_info = PciInfo {
            bus: (pci.bdf >> 8) as u8,
            slot: pci.bdf as u8,
            function: pci.function,
            vendor_id: probe.vendor,
            device_id: probe.device,
            ..Default::default()
        };
        Self {
            card: CardInfo {
                valid: 1,
                pci_info,
                // gpuGenerate32BitId (reference/nvdriver/src/nvidia/kernel/rmapi_node.rs).
                gpu_id: pci.bdf as u32,
                interrupt_line: u16::from(pci.interrupt_line),
                reg_address: pci.bar0,
                reg_size: pci.bar0_size,
                fb_address: pci.bar1,
                fb_size: pci.bar1_size,
                ..Default::default()
            },
            probe,
            gsp: None,
        }
    }
}

pub(crate) trait FirmwareControl {
    fn control(&mut self, cmd: u32, params: &mut [u8]) -> Result<(), NvStatus>;
    fn gpu_open(&mut self) -> Result<u32, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn gpu_alloc(&mut self, _: u32, _: u32, _: u32, _: u32, _: &mut [u8]) -> Result<(), NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn gpu_free(&mut self, _: u32, _: u32, _: u32) -> Result<(), NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn gpu_channel_control(
        &mut self,
        _: u32,
        _: u32,
        _: u32,
        _: &mut [u8],
    ) -> Result<(), NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn gpu_vram_cpu(&mut self, _: u32, _: u32, _: u64, _: u64) -> Result<u64, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn gpu_map(
        &mut self,
        _: u32,
        _: u32,
        _: u32,
        _: u64,
        _: u64,
        _: u64,
        _: &[u64],
        _: bool,
    ) -> Result<u64, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn gpu_unmap(&mut self, _: u32, _: u32, _: u32, _: u64, _: u64) -> Result<(), NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
}

pub(crate) trait ClientMemory {
    type Buffer: Clone;
    type Mapping;

    fn allocate(&self, bytes: u64) -> Result<Self::Buffer, NvStatus>;
    fn map(
        &self,
        buffer: &Self::Buffer,
        offset: u64,
        bytes: u64,
    ) -> Result<Self::Mapping, NvStatus>;
    fn map_physical(&self, _: u64, _: u64) -> Result<Self::Mapping, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn dma_pages(&self, _: &Self::Buffer, _: u64, _: u64) -> Result<Vec<u64>, NvStatus> {
        Err(NvStatus::NOT_SUPPORTED)
    }
    fn surface_pages(&self, buffer: &Self::Buffer, size: u64) -> Result<Vec<u64>, NvStatus> {
        self.dma_pages(buffer, 0, size)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Handle {
    root: u32,
    object: u32,
}

impl Handle {
    fn new(root: u32, object: u32) -> Self {
        Self { root, object }
    }
}

enum Kind<B> {
    Root,
    Device,
    Subdevice,
    System { buffer: B, size: u64, shared: bool },
    // DMA only. Never eligible for CPU mapping, duplication or channel backing.
    Imported { buffer: B, size: u64 },
    Gpu { class: u32, size: u64 },
    Usermode,
}

struct Object<B> {
    handle: Handle,
    parent: u32,
    kind: Kind<B>,
}

struct Mapping<M> {
    cookie: u32,
    handle: Handle,
    device: u32,
    memory: M,
    read_only: bool,
    cache: u32,
}

struct Event {
    id: u32,
    device: Handle,
}

pub(crate) struct Client<M: ClientMemory> {
    backend: M,
    // Drop mappings before backing objects.
    mappings: Vec<Mapping<M::Mapping>>,
    objects: Vec<Object<M::Buffer>>,
    events: Vec<Event>,
    last_cookie: u32,
    last_event: u32,
    gpu_roots: Vec<(u32, u32, bool)>,
    gpu_mappings: Vec<(Handle, u32, u64, u64)>,
    // Group-owned pins are recorded before a possibly uncertain constructor.
    // Keep sysmem/VRAM handles and DMA mappings until confirmed group/root FREE.
    channel_pins: Vec<(Handle, Handle)>,
}

fn reserve_one<T>(table: &mut Vec<T>, limit: usize) -> Result<(), NvStatus> {
    if table.len() >= limit {
        return Err(NvStatus::INSUFFICIENT_RESOURCES);
    }
    table
        .try_reserve(1)
        .map_err(|_| NvStatus::INSUFFICIENT_RESOURCES)
}

impl<M: ClientMemory> Client<M> {
    pub fn new(backend: M) -> Self {
        Self {
            backend,
            mappings: Vec::new(),
            objects: Vec::new(),
            events: Vec::new(),
            last_cookie: 0,
            last_event: 0,
            gpu_roots: Vec::new(),
            gpu_mappings: Vec::new(),
            channel_pins: Vec::new(),
        }
    }

    pub fn mapping(&self, cookie: u32) -> Option<(&M::Mapping, bool)> {
        self.mappings
            .iter()
            .find(|record| record.cookie == cookie)
            .map(|record| (&record.memory, record.read_only))
    }

    pub fn mapping_cache(&self, cookie: u32) -> u32 {
        self.mappings
            .iter()
            .find(|record| record.cookie == cookie)
            .map_or(0, |record| record.cache)
    }

    pub fn close_gpu(&mut self, mut firmware: Option<&mut dyn FirmwareControl>) -> bool {
        while let Some((host, root, _)) = self.gpu_roots.last().copied() {
            let Some(firmware) = firmware.as_deref_mut() else {
                return false;
            };
            if firmware.gpu_free(root, 0, root).is_err() {
                return false;
            }
            self.gpu_roots.pop();
            self.mappings.retain(|record| record.handle.root != host);
            self.gpu_mappings.retain(|record| record.0.root != host);
            self.channel_pins.retain(|record| record.0.root != host);
            self.events.retain(|event| event.device.root != host);
            self.objects.retain(|object| object.handle.root != host);
        }
        true
    }

    pub fn revoke_cpu_mappings(&mut self) {
        // Backing objects remain owned/pinned if teardown was uncertain, but a
        // closed process must not keep aliases into VRAM that a later reset reuses.
        self.mappings.clear();
        self.events.clear();
    }

    fn promote(&mut self, root: u32, firmware: &mut dyn FirmwareControl) -> Result<u32, NvStatus> {
        if let Some((_, gpu, ready)) = self.gpu_roots.iter().find(|(host, _, _)| *host == root) {
            return if *ready {
                Ok(*gpu)
            } else {
                Err(NvStatus::INVALID_STATE)
            };
        }
        reserve_one(&mut self.gpu_roots, MAX_OBJECTS)?;
        let gpu = firmware.gpu_open()?;
        self.gpu_roots.push((root, gpu, false));
        for object in self
            .objects
            .iter()
            .filter(|object| object.handle.root == root)
        {
            match object.kind {
                Kind::Device => {
                    let mut params = [0; Nv0080AllocParams::SIZE];
                    Nv0080AllocParams {
                        h_client_share: gpu,
                        ..Default::default()
                    }
                    .to_bytes(&mut params)
                    .map_err(|_| NvStatus::INVALID_DATA)?;
                    firmware.gpu_alloc(
                        gpu,
                        gpu,
                        object.handle.object,
                        CLASS_DEVICE,
                        &mut params,
                    )?;
                }
                Kind::Subdevice => firmware.gpu_alloc(
                    gpu,
                    object.parent,
                    object.handle.object,
                    CLASS_SUBDEVICE,
                    &mut [0; 4],
                )?,
                _ => {}
            }
        }
        if let Some(entry) = self.gpu_roots.last_mut() {
            entry.2 = true;
        }
        Ok(gpu)
    }

    fn find(&self, handle: Handle) -> Option<&Object<M::Buffer>> {
        self.objects.iter().find(|object| object.handle == handle)
    }

    fn root(&self, root: u32) -> Result<(), NvStatus> {
        match self.find(Handle::new(root, root)) {
            Some(object) if matches!(object.kind, Kind::Root) => Ok(()),
            _ => Err(NvStatus::INVALID_CLIENT),
        }
    }

    fn object(&self, root: u32, object: u32) -> Result<&Object<M::Buffer>, NvStatus> {
        self.root(root)?;
        self.find(Handle::new(root, object))
            .ok_or(NvStatus::INVALID_OBJECT_HANDLE)
    }

    fn device(&self, root: u32, device: u32) -> Result<(), NvStatus> {
        if !matches!(self.object(root, device)?.kind, Kind::Device) {
            return Err(NvStatus::INVALID_DEVICE);
        }
        Ok(())
    }

    fn reserve_object(&mut self, handle: Handle) -> Result<(), NvStatus> {
        if handle.object == 0 {
            return Err(NvStatus::INVALID_OBJECT_HANDLE);
        }
        if self.find(handle).is_some() {
            return Err(NvStatus::INSERT_DUPLICATE_NAME);
        }
        reserve_one(&mut self.objects, MAX_OBJECTS)
    }

    fn available_handle(&self, root: Option<u32>, base: u32) -> Result<u32, NvStatus> {
        (base..=base + MAX_OBJECTS as u32)
            .find(|&handle| {
                self.find(Handle::new(root.unwrap_or(handle), handle))
                    .is_none()
            })
            .ok_or(NvStatus::INSUFFICIENT_RESOURCES)
    }

    fn allocate(
        &mut self,
        req: &mut RmAlloc,
        params: &mut [u8],
        firmware: Option<&mut dyn FirmwareControl>,
    ) -> Result<(), NvStatus> {
        if req.params_size as usize != params.len() {
            return Err(NvStatus::INVALID_PARAM_STRUCT);
        }
        if req.rights != 0 || req.flags != 0 {
            return Err(NvStatus::NOT_SUPPORTED);
        }

        // NV_ESC_RM_ALLOC also accepts the historical root class aliases 0 and 1
        // (reference/nvdriver-core/nv-core/src/rmapi/escape.rs).
        let root_alloc = matches!(req.class, 0 | 1 | CLASS_ROOT_CLIENT);
        let handle = if root_alloc {
            let root = match (req.h_root, req.h_new) {
                (0, 0) => self.available_handle(None, CLIENT_HANDLE_BASE)?,
                (0, root) | (root, 0) => root,
                (root, object) if root == object => root,
                _ => return Err(NvStatus::INVALID_ARGUMENT),
            };
            Handle::new(root, root)
        } else {
            self.root(req.h_root)?;
            let object = if req.h_new == 0 {
                self.available_handle(Some(req.h_root), RESOURCE_HANDLE_BASE)?
            } else {
                req.h_new
            };
            Handle::new(req.h_root, object)
        };
        let root = handle.root;
        self.reserve_object(handle)?;

        let kind = if root_alloc {
            if req.h_parent != 0 || !params.is_empty() {
                return Err(NvStatus::INVALID_ARGUMENT);
            }
            req.h_root = root;
            Kind::Root
        } else {
            let parent = self.object(root, req.h_parent)?;
            match req.class {
                CLASS_DEVICE if matches!(parent.kind, Kind::Root) => {
                    if self.gpu_roots.iter().any(|entry| entry.0 == root) {
                        return Err(NvStatus::NOT_SUPPORTED);
                    }
                    let args: Nv0080AllocParams = params_read(params)?;
                    if args.device_id != 0 {
                        return Err(NvStatus::INVALID_DEVICE);
                    }
                    if args.h_client_share != 0 && args.h_client_share != root
                        || args.h_target_client != 0
                        || args.h_target_device != 0
                        || args.flags != 0
                        || args.va_mode != 0
                        || args.va_space_size != 0
                        || args.va_start_internal != 0
                        || args.va_limit_internal != 0
                    {
                        return Err(NvStatus::NOT_SUPPORTED);
                    }
                    Kind::Device
                }
                CLASS_SUBDEVICE if matches!(parent.kind, Kind::Device) => {
                    if self.gpu_roots.iter().any(|entry| entry.0 == root) {
                        return Err(NvStatus::NOT_SUPPORTED);
                    }
                    if params_read::<Nv2080AllocParams>(params)?.sub_device_id != 0 {
                        return Err(NvStatus::INVALID_DEVICE);
                    }
                    Kind::Subdevice
                }
                CLASS_MEMORY_SYSTEM if matches!(parent.kind, Kind::Device) => {
                    self.allocate_system(root, params)?
                }
                CLASS_DEVICE | CLASS_SUBDEVICE | CLASS_MEMORY_SYSTEM => {
                    return Err(NvStatus::INVALID_OBJECT_PARENT);
                }
                // These R580 classes need the host-side VAS/PTE, aperture and FIFO
                // paths in reference/nvdriver/src/nvidia/kernel/gsp_route.rs.
                CLASS_VASPACE_FERMI if matches!(parent.kind, Kind::Device) => {
                    let _: NvVaspaceAllocParams = params_read(params)?;
                    let firmware = firmware.ok_or(NvStatus::NOT_SUPPORTED)?;
                    let gpu = self.promote(root, firmware)?;
                    firmware.gpu_alloc(gpu, req.h_parent, handle.object, req.class, params)?;
                    Kind::Gpu {
                        class: req.class,
                        size: 0,
                    }
                }
                CLASS_TURING_USERMODE_A if matches!(parent.kind, Kind::Subdevice) => {
                    if !params.is_empty() {
                        return Err(NvStatus::INVALID_PARAM_STRUCT);
                    }
                    self.promote(root, firmware.ok_or(NvStatus::NOT_SUPPORTED)?)?;
                    Kind::Usermode
                }
                CLASS_VASPACE_FERMI => return Err(NvStatus::INVALID_OBJECT_PARENT),
                CLASS_MEMORY_LOCAL_USER if matches!(parent.kind, Kind::Device) => {
                    let mut args: NvMemoryAllocParams = params_read(params)?;
                    if args.owner != 0 && args.owner != root {
                        return Err(NvStatus::INVALID_CLIENT);
                    }
                    let firmware = firmware.ok_or(NvStatus::NOT_SUPPORTED)?;
                    let gpu = self.promote(root, firmware)?;
                    args.owner = gpu;
                    params_write(args, params)?;
                    firmware.gpu_alloc(gpu, req.h_parent, handle.object, req.class, params)?;
                    let mut args: NvMemoryAllocParams = params_read(params)?;
                    args.owner = root;
                    params_write(args, params)?;
                    Kind::Gpu {
                        class: req.class,
                        size: args.size,
                    }
                }
                CLASS_MEMORY_VIRTUAL | CLASS_MEMORY_VIRTUAL_NV50 => {
                    return unsupported_alloc::<NvMemoryAllocParams>(params);
                }
                CLASS_KEPLER_CHANNEL_GROUP_A => {
                    if !matches!(parent.kind, Kind::Device) {
                        return Err(NvStatus::INVALID_OBJECT_PARENT);
                    }
                    let args: NvChannelGroupAllocParams = params_read(params)?;
                    let space = self.object(root, args.h_va_space)?;
                    if space.parent != req.h_parent
                        || !matches!(
                            space.kind,
                            Kind::Gpu {
                                class: CLASS_VASPACE_FERMI,
                                ..
                            }
                        )
                    {
                        return Err(NvStatus::INVALID_OBJECT_HANDLE);
                    }
                    let firmware = firmware.ok_or(NvStatus::NOT_SUPPORTED)?;
                    let gpu = self.promote(root, firmware)?;
                    firmware.gpu_alloc(gpu, req.h_parent, handle.object, req.class, params)?;
                    Kind::Gpu {
                        class: req.class,
                        size: 0,
                    }
                }
                CLASS_TURING_CHANNEL_GPFIFO_A => {
                    if !matches!(
                        parent.kind,
                        Kind::Gpu {
                            class: CLASS_KEPLER_CHANNEL_GROUP_A,
                            ..
                        }
                    ) {
                        return Err(NvStatus::INVALID_OBJECT_PARENT);
                    }
                    let device = parent.parent;
                    let args: NvChannelAllocParams = params_read(params)?;
                    for memory in [args.h_object_buffer, args.h_userd_memory[0]] {
                        let backing = self.object(root, memory)?;
                        if backing.parent != device
                            || !matches!(
                                backing.kind,
                                Kind::System { .. }
                                    | Kind::Gpu {
                                        class: CLASS_MEMORY_LOCAL_USER,
                                        ..
                                    }
                            )
                        {
                            return Err(NvStatus::INVALID_OBJECT_HANDLE);
                        }
                    }
                    let firmware = firmware.ok_or(NvStatus::NOT_SUPPORTED)?;
                    let gpu = self.promote(root, firmware)?;
                    self.channel_pins
                        .try_reserve(2)
                        .map_err(|_| NvStatus::INSUFFICIENT_RESOURCES)?;
                    for memory in [args.h_object_buffer, args.h_userd_memory[0]] {
                        self.channel_pins
                            .push((Handle::new(root, req.h_parent), Handle::new(root, memory)));
                    }
                    firmware.gpu_alloc(gpu, req.h_parent, handle.object, req.class, params)?;
                    Kind::Gpu {
                        class: req.class,
                        size: 0,
                    }
                }
                CLASS_TURING_A | CLASS_TURING_DMA_COPY_A | CLASS_TURING_COMPUTE_A => {
                    if !matches!(
                        parent.kind,
                        Kind::Gpu {
                            class: CLASS_TURING_CHANNEL_GPFIFO_A,
                            ..
                        }
                    ) || !params.is_empty()
                    {
                        return Err(NvStatus::INVALID_OBJECT_PARENT);
                    }
                    let firmware = firmware.ok_or(NvStatus::NOT_SUPPORTED)?;
                    let gpu = self.promote(root, firmware)?;
                    firmware.gpu_alloc(gpu, req.h_parent, handle.object, req.class, params)?;
                    Kind::Gpu {
                        class: req.class,
                        size: 0,
                    }
                }
                CLASS_EVENT | CLASS_EVENT_OS_EVENT | CLASS_FERMI_CONTEXT_SHARE_A => {
                    return Err(NvStatus::NOT_SUPPORTED);
                }
                _ => return Err(NvStatus::INVALID_CLASS),
            }
        };
        self.objects.push(Object {
            handle,
            parent: req.h_parent,
            kind,
        });
        req.h_new = handle.object;
        Ok(())
    }

    fn allocate_system(&self, root: u32, params: &mut [u8]) -> Result<Kind<M::Buffer>, NvStatus> {
        let args: NvMemoryAllocParams = params_read(params)?;
        let supported = NvMemoryAllocParams {
            owner: args.owner,
            flags: args.flags,
            attr: args.attr,
            size: args.size,
            alignment: args.alignment,
            numa_node: args.numa_node,
            ..Default::default()
        };
        let supported_flags = mem_flags::ALLOC_ALIGNMENT_HINT | mem_flags::ALLOC_ALIGNMENT_FORCE;
        let supported_attr = mem_attr::LOCATION_PCI
            | mem_attr::COHERENCY_CACHED
            | mem_attr::PHYSICALITY_CONTIGUOUS
            | mem_attr::PHYSICALITY_NONCONTIGUOUS;
        if args != supported
            || (args.owner != 0 && args.owner != root)
            || args.flags & !supported_flags != 0
            || args.attr & !supported_attr != 0
            || args.attr & (3 << 27) == 3 << 27
            || !matches!(args.alignment, 0 | GSP_PAGE)
            || !matches!(args.numa_node, 0 | -1)
        {
            return Err(NvStatus::NOT_SUPPORTED);
        }
        if args.size == 0 || args.size > MAX_SYSTEM_BYTES {
            return Err(NvStatus::INVALID_LIMIT);
        }
        let size = args.size.next_multiple_of(GSP_PAGE);
        self.check_memory_budget(size)?;
        let buffer = self.backend.allocate(size)?;
        params_write(
            NvMemoryAllocParams {
                owner: root,
                size,
                limit: size - 1,
                alignment: GSP_PAGE,
                attr: mem_attr::LOCATION_PCI
                    | mem_attr::COHERENCY_CACHED
                    | mem_attr::PHYSICALITY_NONCONTIGUOUS,
                ..args
            },
            params,
        )?;
        Ok(Kind::System {
            buffer,
            size,
            shared: false,
        })
    }

    // Only reachable from the private queue after the task and IOSurface
    // descriptor checks. The queue uses its own promoted root, not IOAccelTask's.
    pub fn import_surface(
        &mut self,
        root: u32,
        device: u32,
        memory: u32,
        buffer: M::Buffer,
        size: u64,
    ) -> Result<(), NvStatus> {
        self.device(root, device)?;
        let (_, gpu, _) = self
            .gpu_roots
            .iter()
            .find(|entry| entry.0 == root && entry.2)
            .ok_or(NvStatus::INVALID_STATE)?;
        if memory == *gpu || memory == u32::MAX {
            return Err(NvStatus::INVALID_OBJECT_HANDLE);
        }
        if size == 0 || size % GSP_PAGE != 0 || size > MAX_SYSTEM_BYTES {
            return Err(NvStatus::INVALID_LIMIT);
        }
        self.check_memory_budget(size)?;
        let handle = Handle::new(root, memory);
        self.reserve_object(handle)?;
        self.objects.push(Object {
            handle,
            parent: device,
            kind: Kind::Imported { buffer, size },
        });
        Ok(())
    }

    fn check_memory_budget(&self, size: u64) -> Result<(), NvStatus> {
        let allocated = self
            .objects
            .iter()
            .filter_map(|object| match object.kind {
                Kind::System { size, .. } | Kind::Imported { size, .. } => Some(size),
                _ => None,
            })
            .sum::<u64>();
        if size > MAX_SYSTEM_BYTES - allocated {
            return Err(NvStatus::INSUFFICIENT_RESOURCES);
        }
        Ok(())
    }

    fn free(
        &mut self,
        req: RmFree,
        firmware: Option<&mut dyn FirmwareControl>,
    ) -> Result<(), NvStatus> {
        let object = self.object(req.h_root, req.h_object)?;
        if req.h_parent != 0 && req.h_parent != object.parent {
            return Err(NvStatus::INVALID_OBJECT_PARENT);
        }
        let handle = object.handle;
        if self.channel_pins.iter().any(|p| p.1 == handle) {
            return Err(NvStatus::INVALID_STATE);
        }
        if self.gpu_mappings.iter().any(|entry| entry.0 == handle) {
            return Err(NvStatus::INVALID_STATE);
        }
        if let Some((at, (_, gpu, _))) = self
            .gpu_roots
            .iter()
            .enumerate()
            .find(|(_, (host, _, _))| *host == req.h_root)
        {
            // A GPU root is retired as a unit. Do not permit parent or VASpace
            // frees to leave channels or table users alive outside the subtree.
            if matches!(object.kind, Kind::Root) {
                firmware
                    .ok_or(NvStatus::NOT_SUPPORTED)?
                    .gpu_free(*gpu, 0, *gpu)?;
                self.gpu_roots.remove(at);
                self.gpu_mappings.retain(|entry| entry.0.root != req.h_root);
                self.channel_pins.retain(|entry| entry.0.root != req.h_root);
            } else if matches!(
                object.kind,
                Kind::Gpu {
                    class: CLASS_MEMORY_LOCAL_USER | CLASS_KEPLER_CHANNEL_GROUP_A,
                    ..
                }
            ) {
                firmware.ok_or(NvStatus::NOT_SUPPORTED)?.gpu_free(
                    *gpu,
                    req.h_parent,
                    req.h_object,
                )?;
                self.channel_pins.retain(|entry| entry.0 != handle);
            } else if matches!(
                object.kind,
                Kind::Gpu { .. } | Kind::Device | Kind::Subdevice
            ) {
                return Err(NvStatus::NOT_SUPPORTED);
            }
        }

        // Parents are inserted before children. Remove leaves first so every
        // ancestry walk can still find its parents.
        for index in (0..self.objects.len()).rev() {
            let child = self.objects[index].handle;
            if child.root != handle.root {
                continue;
            }
            let mut current = child.object;
            while current != 0 && current != handle.object {
                current = self
                    .find(Handle::new(child.root, current))
                    .map_or(0, |o| o.parent);
            }
            if current == handle.object {
                self.mappings.retain(|mapping| mapping.handle != child);
                self.events.retain(|event| event.device != child);
                self.objects.remove(index);
            }
        }
        Ok(())
    }

    fn map(
        &mut self,
        req: &mut RmMapMemory,
        inventory: &Inventory,
        firmware: Option<&mut dyn FirmwareControl>,
    ) -> Result<RmMapMemoryScalars, NvStatus> {
        let handle = Handle::new(req.h_client, req.h_memory);
        reserve_one(&mut self.mappings, MAX_MAPPINGS)?;
        let cookie = self
            .last_cookie
            .checked_add(1)
            .filter(|&value| value <= NVD_MEM_COOKIE_MAX)
            .ok_or(NvStatus::INSUFFICIENT_RESOURCES)?;

        let object = self.object(handle.root, handle.object)?;
        if let Kind::Gpu {
            class: CLASS_MEMORY_LOCAL_USER,
            size,
        } = object.kind
        {
            self.device(req.h_client, req.h_device)?;
            if object.parent != req.h_device
                || req.flags != 0
                || req.length == 0
                || req.offset % GSP_PAGE != 0
                || req
                    .offset
                    .checked_add(req.length)
                    .is_none_or(|end| end > size)
            {
                return Err(NvStatus::INVALID_ARGUMENT);
            }
            let gpu = self
                .gpu_roots
                .iter()
                .find(|entry| entry.0 == req.h_client)
                .ok_or(NvStatus::INVALID_STATE)?
                .1;
            let physical = firmware.ok_or(NvStatus::NOT_SUPPORTED)?.gpu_vram_cpu(
                gpu,
                req.h_memory,
                req.offset,
                req.length,
            )?;
            let memory = self.backend.map_physical(physical, req.length)?;
            self.mappings.push(Mapping {
                cookie,
                handle,
                device: req.h_device,
                memory,
                read_only: false,
                cache: 2,
            });
            self.last_cookie = cookie;
            req.p_linear_address = u64::from(cookie);
            return Ok(RmMapMemoryScalars {
                map_cookie: u64::from(cookie),
                out_address_key: u64::from(cookie),
                actual_len: req.length,
                out_flags: 0,
            });
        }
        if matches!(object.kind, Kind::Usermode) {
            if object.parent != req.h_device
                || req.flags != 0
                || req.offset != 0
                || req.length != 0x10000
            {
                return Err(NvStatus::INVALID_ARGUMENT);
            }
            // memory.rs::CLASS_TURING_USERMODE / fifo.rs: TU106 BAR0 doorbell
            // window. Never map a user-selected register range.
            if inventory.card.reg_size < 0xbc0000 {
                return Err(NvStatus::INVALID_ADDRESS);
            }
            let physical = inventory
                .card
                .reg_address
                .checked_add(0xbb0000)
                .ok_or(NvStatus::INVALID_ADDRESS)?;
            let memory = self.backend.map_physical(physical, req.length)?;
            self.mappings.push(Mapping {
                cookie,
                handle,
                device: req.h_device,
                memory,
                read_only: false,
                cache: 1,
            });
            self.last_cookie = cookie;
            req.p_linear_address = u64::from(cookie);
            return Ok(RmMapMemoryScalars {
                map_cookie: u64::from(cookie),
                out_address_key: u64::from(cookie),
                actual_len: req.length,
                out_flags: 0,
            });
        }
        self.device(req.h_client, req.h_device)?;
        if object.parent != req.h_device {
            return Err(NvStatus::INVALID_OBJECT_PARENT);
        }
        let Kind::System { buffer, size, .. } = &object.kind else {
            return Err(NvStatus::NOT_SUPPORTED);
        };
        memory::map_flags(req.flags).map_err(|status| NvStatus(status.0))?;
        if req.flags & 3 == 2 {
            // XNU mappings have no write-only protection.
            return Err(NvStatus::NOT_SUPPORTED);
        }
        memory::map_range(*size, req.offset, req.length).map_err(|status| NvStatus(status.0))?;
        let read_only = memory::map_protection(req.flags) == 1;
        let memory = self.backend.map(buffer, req.offset, req.length)?;
        self.mappings.push(Mapping {
            cookie,
            handle,
            device: req.h_device,
            memory,
            read_only,
            cache: 0,
        });
        self.last_cookie = cookie;
        let out_address_key = u64::from(cookie);
        req.p_linear_address = out_address_key;
        Ok(RmMapMemoryScalars {
            map_cookie: u64::from(NvdMemoryCookie::MapSlot(cookie).to_raw()),
            out_address_key,
            actual_len: req.length,
            out_flags: u64::from(if read_only {
                map_out_flags::READ_ONLY
            } else {
                map_out_flags::CACHE_DEFAULT
            }),
        })
    }

    fn unmap(&mut self, req: RmUnmapMemory) -> Result<(), NvStatus> {
        let handle = Handle::new(req.h_client, req.h_memory);
        let object = self.object(req.h_client, req.h_memory)?;
        if !matches!(object.kind, Kind::Usermode) {
            self.device(req.h_client, req.h_device)?;
        } else if object.parent != req.h_device {
            return Err(NvStatus::INVALID_OBJECT_PARENT);
        }
        let slot = self
            .mappings
            .iter()
            .position(|mapping| {
                mapping.handle == handle
                    && mapping.device == req.h_device
                    && u64::from(mapping.cookie) == req.p_linear_address
            })
            .ok_or(NvStatus::INVALID_ADDRESS)?;
        self.mappings.remove(slot);
        Ok(())
    }

    fn check_dma(&self, root: u32, device: u32, dma: u32, memory: u32) -> Result<(), NvStatus> {
        self.device(root, device)?;
        self.object(root, memory)?;
        if dma != 0 {
            self.object(root, dma)?;
        }
        Err(NvStatus::NOT_SUPPORTED)
    }

    fn map_dma(
        &mut self,
        req: &mut RmMapMemoryDma,
        firmware: Option<&mut dyn FirmwareControl>,
    ) -> Result<(), NvStatus> {
        self.device(req.h_client, req.h_device)?;
        let space = self.object(req.h_client, req.h_dma)?;
        if space.parent != req.h_device
            || !matches!(
                space.kind,
                Kind::Gpu {
                    class: CLASS_VASPACE_FERMI,
                    ..
                }
            )
        {
            return Err(NvStatus::INVALID_OBJECT_HANDLE);
        }
        if req.flags != 0
            || req.flags2 != 0
            || req.kind_override != 0
            || req.offset % GSP_PAGE != 0
            || req.length == 0
            || req.length % GSP_PAGE != 0
        {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let memory = self.object(req.h_client, req.h_memory)?;
        if memory.parent != req.h_device {
            return Err(NvStatus::INVALID_OBJECT_PARENT);
        }
        let read_only = matches!(memory.kind, Kind::Imported { .. });
        let (size, pages) = match &memory.kind {
            Kind::Imported { buffer, size } => {
                if req.offset != 0 || req.length != *size {
                    return Err(NvStatus::INVALID_LIMIT);
                }
                if self
                    .gpu_mappings
                    .iter()
                    .any(|entry| entry.0 == memory.handle)
                {
                    return Err(NvStatus::INVALID_STATE);
                }
                (*size, self.backend.surface_pages(buffer, *size)?)
            }
            Kind::System { buffer, size, .. } => {
                if req
                    .offset
                    .checked_add(req.length)
                    .is_none_or(|end| end > *size)
                {
                    return Err(NvStatus::INVALID_LIMIT);
                }
                (
                    *size,
                    self.backend.dma_pages(buffer, req.offset, req.length)?,
                )
            }
            Kind::Gpu {
                class: CLASS_MEMORY_LOCAL_USER,
                size,
            } => (*size, Vec::new()),
            _ => return Err(NvStatus::NOT_SUPPORTED),
        };
        if req
            .offset
            .checked_add(req.length)
            .is_none_or(|end| end > size)
        {
            return Err(NvStatus::INVALID_LIMIT);
        }
        reserve_one(&mut self.gpu_mappings, MAX_MAPPINGS)?;
        let gpu = self
            .gpu_roots
            .iter()
            .find(|entry| entry.0 == req.h_client && entry.2)
            .ok_or(NvStatus::INVALID_STATE)?
            .1;
        // Retain backing before PTE publication; an error may leave a partial
        // mapping that must outlive the failed request until root retirement.
        let at = self.gpu_mappings.len();
        self.gpu_mappings.push((
            Handle::new(req.h_client, req.h_memory),
            req.h_dma,
            req.dma_offset,
            req.length,
        ));
        let address = firmware.ok_or(NvStatus::NOT_SUPPORTED)?.gpu_map(
            gpu,
            req.h_dma,
            req.h_memory,
            req.offset,
            req.dma_offset,
            req.length,
            &pages,
            read_only,
        )?;
        self.gpu_mappings[at].2 = address;
        req.dma_offset = address;
        Ok(())
    }

    fn unmap_dma(
        &mut self,
        req: &RmUnmapMemoryDma,
        firmware: Option<&mut dyn FirmwareControl>,
    ) -> Result<(), NvStatus> {
        if self
            .channel_pins
            .iter()
            .any(|p| p.1 == Handle::new(req.h_client, req.h_memory))
        {
            return Err(NvStatus::INVALID_STATE);
        }
        self.device(req.h_client, req.h_device)?;
        if req.flags != 0 {
            return Err(NvStatus::NOT_SUPPORTED);
        }
        let handle = Handle::new(req.h_client, req.h_memory);
        let at = self
            .gpu_mappings
            .iter()
            .position(|entry| {
                entry.0 == handle
                    && entry.1 == req.h_dma
                    && entry.2 == req.dma_offset
                    && entry.3 == req.size
            })
            .ok_or(NvStatus::INVALID_ADDRESS)?;
        let gpu = self
            .gpu_roots
            .iter()
            .find(|entry| entry.0 == req.h_client && entry.2)
            .ok_or(NvStatus::INVALID_STATE)?
            .1;
        firmware.ok_or(NvStatus::NOT_SUPPORTED)?.gpu_unmap(
            gpu,
            req.h_dma,
            req.h_memory,
            req.dma_offset,
            req.size,
        )?;
        self.gpu_mappings.swap_remove(at);
        Ok(())
    }

    fn share(&mut self, req: RmShareObject) -> Result<(), NvStatus> {
        self.root(req.h_client)?;
        let handle = Handle::new(req.h_client, req.h_object);
        let object = self
            .objects
            .iter_mut()
            .find(|o| o.handle == handle)
            .ok_or(NvStatus::INVALID_OBJECT_HANDLE)?;
        let Kind::System { shared, .. } = &mut object.kind else {
            return Err(NvStatus::NOT_SUPPORTED);
        };
        // RS_SHARE_TYPE_ALL and RS_SHARE_ACTION_FLAG_REVOKE
        // (reference/nvdriver-core/nv-core/src/rmapi/server.rs: share_resource).
        // The connection is the ownership boundary for the current share table.
        if req.share_policy.share_type != 1
            || req.share_policy.action > 1
            || req.share_policy.target != 0
            || req.share_policy.access_mask != 0
        {
            return Err(NvStatus::NOT_SUPPORTED);
        }
        *shared = req.share_policy.action == 0;
        Ok(())
    }

    fn duplicate(&mut self, req: RmDupObject) -> Result<(), NvStatus> {
        if req.flags != 0 {
            return Err(NvStatus::NOT_SUPPORTED);
        }
        self.device(req.h_client, req.h_parent)?;
        let handle = Handle::new(req.h_client, req.h_object);
        self.reserve_object(handle)?;
        let source = self.object(req.h_client_src, req.h_object_src)?;
        let Kind::System {
            buffer,
            size,
            shared,
        } = &source.kind
        else {
            return Err(NvStatus::NOT_SUPPORTED);
        };
        if handle.root != source.handle.root && !shared {
            return Err(NvStatus::INSUFFICIENT_PERMISSIONS);
        }
        self.check_memory_budget(*size)?;
        let kind = Kind::System {
            buffer: buffer.clone(),
            size: *size,
            shared: false,
        };
        self.objects.push(Object {
            handle,
            parent: req.h_parent,
            kind,
        });
        Ok(())
    }

    fn alloc_event(&mut self, req: &mut AllocOsEvent) -> Result<(), NvStatus> {
        self.device(req.h_client, req.h_device)?;
        reserve_one(&mut self.events, MAX_EVENTS)?;
        let id = self
            .last_event
            .checked_add(1)
            .ok_or(NvStatus::INSUFFICIENT_RESOURCES)?;
        self.events.push(Event {
            id,
            device: Handle::new(req.h_client, req.h_device),
        });
        self.last_event = id;
        req.fd = id;
        Ok(())
    }

    fn free_event(&mut self, req: FreeOsEvent) -> Result<(), NvStatus> {
        self.device(req.h_client, req.h_device)?;
        let device = Handle::new(req.h_client, req.h_device);
        let index = self
            .events
            .iter()
            .position(|event| event.id == req.fd && event.device == device)
            .ok_or(NvStatus::INVALID_EVENT)?;
        self.events.swap_remove(index);
        Ok(())
    }

    pub fn dispatch(
        &mut self,
        selector: NvdSelector,
        inventory: &Inventory,
        firmware: Option<&mut dyn FirmwareControl>,
        top: &mut [u8],
        params: &mut [u8],
        output_scalars: &mut [u64],
    ) -> Result<bool, CallError> {
        // The boolean governs OOL parameter copy-out. The top block always
        // comes back for a valid call, including when it carries an RM error.
        use NvdSelector as Sel;
        match selector {
            Sel::OpenClient => write(inventory.card, top)?,
            Sel::NegotiateVersion => {
                let mut req: RmApiVersion = read(top)?;
                let recognized = match req.cmd {
                    NV_RM_API_VERSION_CMD_STRICT => req.version_str().as_bytes() == DRIVER_VERSION,
                    NV_RM_API_VERSION_CMD_RELAXED => {
                        req.version_str().as_bytes().split(|&b| b == b'.').next()
                            == DRIVER_VERSION.split(|&b| b == b'.').next()
                    }
                    NV_RM_API_VERSION_CMD_QUERY => true,
                    _ => false,
                };
                req.reply = if recognized {
                    NV_RM_API_VERSION_REPLY_RECOGNIZED
                } else {
                    NV_RM_API_VERSION_REPLY_UNRECOGNIZED
                };
                req.version_string = RmApiVersion::with_version(DRIVER_VERSION).version_string;
                write(req, top)?;
            }
            Sel::RmAlloc => {
                let mut req: RmAlloc = read(top)?;
                req.status = raw_status(self.allocate(&mut req, params, firmware));
                write(req, top)?;
                return Ok(req.status == 0);
            }
            Sel::RmFree => {
                let mut req: RmFree = read(top)?;
                req.status = raw_status(self.free(req, firmware));
                write(req, top)?;
            }
            Sel::RmControl => {
                let mut req: RmControl = read(top)?;
                req.status = raw_status(self.control(inventory, firmware, &req, params));
                write(req, top)?;
                return Ok(req.status == 0);
            }
            Sel::RmMapMemory => {
                if output_scalars.len() != 4 {
                    return Err(CallError::BadArgument);
                }
                let mut req: RmMapMemory = read(top)?;
                req.p_linear_address = 0;
                let result = self.map(&mut req, inventory, firmware);
                req.status = result.as_ref().err().copied().unwrap_or(NvStatus::OK).0;
                output_scalars.copy_from_slice(&result.unwrap_or_default().to_array());
                write(req, top)?;
            }
            Sel::RmUnmapMemory => {
                let mut req: RmUnmapMemory = read(top)?;
                req.status = raw_status(self.unmap(req));
                write(req, top)?;
            }
            Sel::RmMapMemoryDma => {
                let mut req: RmMapMemoryDma = read(top)?;
                req.status = if self.gpu_roots.iter().any(|entry| entry.0 == req.h_client) {
                    raw_status(self.map_dma(&mut req, firmware))
                } else {
                    raw_status(self.check_dma(req.h_client, req.h_device, req.h_dma, req.h_memory))
                };
                write(req, top)?;
            }
            Sel::RmUnmapMemoryDma => {
                let mut req: RmUnmapMemoryDma = read(top)?;
                req.status = if self.gpu_roots.iter().any(|entry| entry.0 == req.h_client) {
                    raw_status(self.unmap_dma(&req, firmware))
                } else {
                    raw_status(self.check_dma(req.h_client, req.h_device, req.h_dma, req.h_memory))
                };
                write(req, top)?;
            }
            Sel::RmDupObject => {
                let mut req: RmDupObject = read(top)?;
                req.status = raw_status(self.duplicate(req));
                write(req, top)?;
            }
            Sel::RmShareObject => {
                let mut req: RmShareObject = read(top)?;
                req.status = raw_status(self.share(req));
                write(req, top)?;
            }
            Sel::AllocOsEvent => {
                let mut req: AllocOsEvent = read(top)?;
                req.status = raw_status(self.alloc_event(&mut req));
                write(req, top)?;
            }
            Sel::FreeOsEvent => {
                let mut req: FreeOsEvent = read(top)?;
                req.status = raw_status(self.free_event(req));
                write(req, top)?;
            }
            Sel::RmGetEventData => {
                let mut req: RmGetEventData = read(top)?;
                req.more_events = 0;
                req.status = NvStatus::OK.0;
                write(req, top)?;
            }
            Sel::StageFirmware => return Err(CallError::Unsupported),
        }
        Ok(false)
    }

    fn control(
        &self,
        inventory: &Inventory,
        firmware: Option<&mut dyn FirmwareControl>,
        req: &RmControl,
        params: &mut [u8],
    ) -> Result<(), NvStatus> {
        if req.params_size as usize != params.len() {
            return Err(NvStatus::INVALID_PARAM_STRUCT);
        }
        if req.flags != 0 {
            return Err(NvStatus::INVALID_FLAGS);
        }
        let object = self.object(req.h_client, req.h_object)?;
        if matches!(
            object.kind,
            Kind::Gpu {
                class: CLASS_KEPLER_CHANNEL_GROUP_A | CLASS_TURING_CHANNEL_GPFIFO_A,
                ..
            }
        ) {
            let gpu = self
                .gpu_roots
                .iter()
                .find(|entry| entry.0 == req.h_client && entry.2)
                .ok_or(NvStatus::INVALID_STATE)?
                .1;
            return firmware
                .ok_or(NvStatus::NOT_SUPPORTED)?
                .gpu_channel_control(gpu, req.h_object, req.cmd, params);
        }
        if req.cmd == 0 && params.is_empty() {
            return Ok(());
        }
        if req.cmd == CMD_GPU_NUM_SUBDEVICES && matches!(object.kind, Kind::Device) {
            return params
                .try_into()
                .map(|out: &mut [u8; 4]| *out = 1u32.to_le_bytes())
                .map_err(|_| NvStatus::INVALID_PARAM_STRUCT);
        }
        if !matches!(object.kind, Kind::Subdevice) {
            return Err(NvStatus::NOT_SUPPORTED);
        }

        match req.cmd {
            CMD_GPU_GET_NAME_STRING => {
                let args: CtrlGpuNameString = params_read(params)?;
                let probe = inventory.probe;
                let product = hardware::product(probe.device, probe.subvendor, probe.subdevice)
                    .map_or("NVIDIA TU106", |product| product.name);
                let mut result = CtrlGpuNameString {
                    flags: args.flags,
                    ..Default::default()
                };
                match args.flags {
                    0 => result.set_ascii(product),
                    1 => {
                        for (pair, word) in result
                            .name
                            .chunks_exact_mut(2)
                            .take(63)
                            .zip(product.encode_utf16())
                        {
                            pair.copy_from_slice(&word.to_le_bytes());
                        }
                    }
                    _ => return Err(NvStatus::INVALID_ARGUMENT),
                }
                params_write(result, params)
            }
            CMD_GPU_GET_SHORT_NAME_STRING => {
                let mut name = CtrlGpuShortNameString::default();
                name.name[..5].copy_from_slice(b"TU106");
                params_write(name, params)
            }
            CMD_MC_GET_ARCH_INFO => {
                let boot = inventory.probe.boot;
                params_write(
                    CtrlMcArchInfo {
                        architecture: boot.map_or(ARCH_TURING, |boot| boot.architecture),
                        implementation: boot.map_or(IMPL_TU106, |boot| boot.implementation),
                        revision: boot.map_or(0, |boot| boot.major_rev << 4 | boot.minor_rev),
                        subrevision: boot.map_or(0, |boot| boot.minor_ext_rev as u8),
                        ..Default::default()
                    },
                    params,
                )
            }
            CMD_BUS_GET_PCI_INFO => {
                let p = inventory.probe;
                params_write(
                    CtrlBusPciInfo {
                        pci_device_id: u32::from(p.device) << 16 | u32::from(p.vendor),
                        pci_sub_system_id: u32::from(p.subdevice) << 16 | u32::from(p.subvendor),
                        pci_revision_id: u32::from(p.revision),
                        pci_ext_device_id: 0,
                    },
                    params,
                )
            }
            CMD_FB_GET_INFO_V2 => fb_info(inventory, params),
            _ => control_firmware(firmware, req.cmd, params),
        }
    }
}

fn unsupported_alloc<T: WireStruct>(params: &[u8]) -> Result<(), NvStatus> {
    params_read::<T>(params)?;
    Err(NvStatus::NOT_SUPPORTED)
}

#[inline(never)]
fn fb_info(inventory: &Inventory, params: &mut [u8]) -> Result<(), NvStatus> {
    use fb_info_index::*;
    let mut args: CtrlFbGetInfoV2 = params_read(params)?;
    let count = args.fb_info_list_size as usize;
    if count == 0 || count > FB_INFO_MAX_LIST_SIZE {
        return Err(NvStatus::INVALID_ARGUMENT);
    }
    let ram = inventory.gsp.map_or(0, |info| info.fb_length);
    let heap = inventory.gsp.map_or(0, |info| {
        info.heap_limit
            .checked_sub(info.heap_base)
            .map_or(0, |length| length.saturating_add(1))
    });
    for entry in &mut args.fb_info_list[..count] {
        let bytes = match entry.index {
            BAR1_SIZE => inventory.card.fb_size,
            RAM_SIZE => ram,
            HEAP_SIZE | HEAP_FREE => heap,
            BUS_WIDTH | RAM_TYPE => 0,
            _ => return Err(NvStatus::NOT_SUPPORTED),
        };
        entry.data = u32::try_from(bytes >> 10).unwrap_or(u32::MAX);
    }
    args.fb_info_list[count..].fill(CtrlFbInfoEntry::default());
    params_write(args, params)
}

fn control_firmware(
    firmware: Option<&mut dyn FirmwareControl>,
    cmd: u32,
    params: &mut [u8],
) -> Result<(), NvStatus> {
    // Only send the pointer-free, read-only telemetry used by librmapi.
    // Build the firmware requests from known inputs instead of letting an
    // arbitrary user instruction list run on the GSP's internal subdevice.
    let bytes = match cmd {
        CMD_THERMAL_SYSTEM_EXECUTE_V2 => thermal_exec_v2::SIZE,
        CMD_CLK_GET_INFO_V2 => clk_info_v2::SIZE,
        CMD_PMGR_PWR_MONITOR_GET_STATUS => power_ctrl::PWR_MONITOR_STATUS_SIZE,
        CMD_PMGR_PWR_POLICY_IDX_LIMIT_ARB_OUTPUT_GET => power_ctrl::PWR_LIMIT_GET_SIZE,
        CMD_PERF_GET_UTILIZATION_V2 => perf_util_v2::SIZE,
        _ => return Err(NvStatus::NOT_SUPPORTED),
    };
    if params.len() != bytes {
        return Err(NvStatus::INVALID_PARAM_STRUCT);
    }
    let firmware = firmware.ok_or(NvStatus::NOT_SUPPORTED)?;
    match cmd {
        CMD_THERMAL_SYSTEM_EXECUTE_V2 => {
            thermal_exec_v2::build_temp_query(params).map_err(|_| NvStatus::INVALID_PARAM_STRUCT)?
        }
        CMD_CLK_GET_INFO_V2 => {
            clk_info_v2::build_query(params, &[clk_info_v2::DOMAIN_GPC, clk_info_v2::DOMAIN_MCLK])
                .map_err(|_| NvStatus::INVALID_PARAM_STRUCT)?
        }
        _ => params.fill(0),
    }
    firmware.control(cmd, params).map_err(|status| {
        if is_permanent_unsupported_rm_status(status.0) {
            NvStatus::NOT_SUPPORTED
        } else {
            status
        }
    })
}
