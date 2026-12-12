//! Offline `MockTransport` simulating an NVIDIA GeForce RTX 2060 (TU106, `10de:1f08`, 6 GiB VRAM)
//! for unit tests and `nvd-smi --mock`.

use crate::error::LibRmError;
use crate::transport::{MapMemoryResult, RmTransport};
use nvd_uapi::{
    clk_info_v2, fb_info_index, map_out_flags, perf_util_v2, power_ctrl, thermal_exec_v2,
    AllocOsEvent, CardInfo, CtrlBusPciInfo, CtrlFbGetInfoV2, CtrlGpuNameString,
    CtrlGpuShortNameString, CtrlMcArchInfo, FreeOsEvent, NvChannelAllocParams, NvMemoryAllocParams,
    NvStatus, PciInfo, RmAlloc, RmApiVersion, RmControl, RmDupObject, RmFree, RmGetEventData,
    RmMapMemory, RmMapMemoryDma, RmMapMemoryScalars, RmShareObject, RmUnmapMemory, RmUnmapMemoryDma,
    WireStruct, ARCH_TURING, CLASS_BINARY_API, CLASS_DEVICE, CLASS_EVENT, CLASS_EVENT_OS_EVENT,
    CLASS_FERMI_CONTEXT_SHARE_A, CLASS_KEPLER_CHANNEL_GROUP_A, CLASS_MEMORY_LOCAL_USER,
    CLASS_MEMORY_SYSTEM, CLASS_MEMORY_VIRTUAL, CLASS_MEMORY_VIRTUAL_NV50, CLASS_ROOT_CLIENT,
    CLASS_SUBDEVICE, CLASS_TURING_A, CLASS_TURING_CHANNEL_GPFIFO_A, CLASS_TURING_COMPUTE_A,
    CLASS_TURING_DMA_COPY_A, CLASS_TURING_USERMODE_A, CLASS_VASPACE_FERMI,
    CMD_BUS_GET_PCI_INFO, CMD_CLK_GET_INFO_V2, CMD_FB_GET_INFO_V2, CMD_GPU_GET_NAME_STRING,
    CMD_GPU_GET_SHORT_NAME_STRING, CMD_GPU_NUM_SUBDEVICES, CMD_MC_GET_ARCH_INFO,
    CMD_MC_GET_MANUFACTURER, CMD_PERF_GET_UTILIZATION_V2, CMD_PMGR_PWR_MONITOR_GET_STATUS,
    CMD_PMGR_PWR_POLICY_IDX_LIMIT_ARB_OUTPUT_GET, CMD_THERMAL_SYSTEM_EXECUTE_V2, DRIVER_VERSION,
    IMPL_TU106, NV_RM_API_VERSION_REPLY_RECOGNIZED, NV_RM_API_VERSION_REPLY_UNRECOGNIZED,
};
use std::collections::{BTreeMap, VecDeque};

/// Simulated GPU hardware profile for [`MockTransport`].
#[derive(Clone, Debug)]
pub struct MockGpuConfig {
    pub gpu_name: &'static str,
    pub short_name: &'static str,
    pub domain: u32,
    pub bus: u8,
    pub slot: u8,
    pub function: u8,
    pub vendor_id: u16,
    pub device_id: u16,
    pub subsystem_id: u32,
    pub revision_id: u32,
    pub architecture: u32,
    pub implementation: u32,
    pub vram_bytes: u64,
    pub bar0_address: u64,
    pub bar0_size: u64,
    pub bar1_address: u64,
    pub bar1_size: u64,
    pub bus_width_bits: u32,
    pub temperature_c: u32,
    pub power_draw_mw: u32,
    pub power_limit_mw: u32,
    pub gpc_clock_khz: u32,
    pub mem_clock_khz: u32,
    pub gpu_util_pct: u32,
    pub mem_util_pct: u32,
}

impl MockGpuConfig {
    /// NVIDIA GeForce RTX 2060 (TU106-200A, PCI `10de:1f08`, 6 GiB GDDR6 192-bit).
    /// Values cross-checked against [`core/nv-core/src/hardware/generated.rs:502`](../../../../core/nv-core/src/hardware/generated.rs#L502)
    /// and [`core/nv-core/src/gpu/chip_arch.rs`](../../../../core/nv-core/src/gpu/chip_arch.rs).
    pub fn rtx_2060_tu106() -> Self {
        Self {
            gpu_name: "NVIDIA GeForce RTX 2060",
            short_name: "TU106",
            domain: 0,
            bus: 1,
            slot: 0,
            function: 0,
            vendor_id: 0x10de,
            device_id: 0x1f08,
            subsystem_id: 0x1f08_10de,
            revision_id: 0xa1,
            architecture: ARCH_TURING,
            implementation: IMPL_TU106,
            vram_bytes: 6u64 << 30, // 6 GiB (6,291,456 KiB)
            bar0_address: 0xde00_0000,
            bar0_size: 0x0100_0000, // 16 MiB
            bar1_address: 0xc000_0000,
            bar1_size: 0x1000_0000, // 256 MiB aperture
            bus_width_bits: 192,
            temperature_c: 42,
            power_draw_mw: 18_500,
            power_limit_mw: 160_000,
            gpc_clock_khz: 1_365_000,
            mem_clock_khz: 7_000_000,
            gpu_util_pct: 3,
            mem_util_pct: 5,
        }
    }
}

impl Default for MockGpuConfig {
    fn default() -> Self {
        Self::rtx_2060_tu106()
    }
}

#[derive(Clone, Debug)]
struct MockObject {
    parent: u32,
    class: u32,
    vram_bytes: u64,
    alloc_size: u64,
    submit_token: u32,
}

struct MockCpuMapping {
    h_memory: u32,
    _backing: Box<[u8]>,
}

#[derive(Clone, Copy, Debug)]
struct MockDmaMapping {
    h_dma: u32,
    h_memory: u32,
    dma_offset: u64,
}

/// Pure-Rust in-memory RM simulator implementing [`RmTransport`].
pub struct MockTransport {
    pub config: MockGpuConfig,
    next_handle: u32,
    next_cookie: u32,
    next_cid: u32,
    next_event_id: u32,
    next_gpu_va: u64,
    version_negotiated: bool,
    clients: BTreeMap<u32, ()>,
    objects: BTreeMap<(u32, u32), MockObject>,
    cpu_mappings: BTreeMap<u64, MockCpuMapping>,
    dma_mappings: Vec<MockDmaMapping>,
    os_events: BTreeMap<(u32, u32), ()>,
    pending_events: VecDeque<Vec<u8>>,
    allocated_vram: u64,
    /// Tracks whether an oversized (>4 KiB) RM_CONTROL OOL path was exercised in tests.
    pub ool_control_count: usize,
}

impl Default for MockTransport {
    fn default() -> Self {
        Self::new(MockGpuConfig::rtx_2060_tu106())
    }
}

impl MockTransport {
    pub fn new(config: MockGpuConfig) -> Self {
        Self {
            config,
            next_handle: 0xc1d0_0001,
            next_cookie: 1,
            next_cid: 1,
            next_event_id: 100,
            next_gpu_va: 0x0000_0010_0000_0000,
            version_negotiated: false,
            clients: BTreeMap::new(),
            objects: BTreeMap::new(),
            cpu_mappings: BTreeMap::new(),
            dma_mappings: Vec::new(),
            os_events: BTreeMap::new(),
            pending_events: VecDeque::new(),
            allocated_vram: 128 * 1024 * 1024, // 128 MiB reserved/baseline firmware + display FB
            ool_control_count: 0,
        }
    }

    pub fn push_mock_event(&mut self, data: Vec<u8>) {
        self.pending_events.push_back(data);
    }

    pub fn allocated_vram_bytes(&self) -> u64 {
        self.allocated_vram
    }

    fn alloc_handle(&mut self, requested: u32, client: u32) -> Result<u32, NvStatus> {
        if requested != 0 {
            if self.objects.contains_key(&(client, requested)) {
                return Err(NvStatus::INVALID_OBJECT_HANDLE);
            }
            return Ok(requested);
        }
        loop {
            let h = self.next_handle;
            self.next_handle = self.next_handle.wrapping_add(1).max(0xc1d0_0001);
            if !self.clients.contains_key(&h) && !self.objects.contains_key(&(client, h)) {
                return Ok(h);
            }
        }
    }

    fn free_object_recursive(&mut self, h_client: u32, h_object: u32) -> NvStatus {
        if h_object == h_client {
            if self.clients.remove(&h_client).is_none() {
                return NvStatus::INVALID_CLIENT;
            }
            let keys: Vec<(u32, u32)> = self
                .objects
                .keys()
                .copied()
                .filter(|(c, _)| *c == h_client)
                .collect();
            for (_, obj) in keys {
                if let Some(removed) = self.objects.remove(&(h_client, obj)) {
                    self.allocated_vram = self.allocated_vram.saturating_sub(removed.vram_bytes);
                }
            }
            self.cpu_mappings
                .retain(|_, m| !self.objects.is_empty() && m.h_memory != h_object);
            self.cpu_mappings.clear();
            self.dma_mappings.clear();
            self.os_events.retain(|(c, _), _| *c != h_client);
            return NvStatus::OK;
        }

        if !self.clients.contains_key(&h_client) {
            return NvStatus::INVALID_CLIENT;
        }
        let Some(removed) = self.objects.remove(&(h_client, h_object)) else {
            return NvStatus::OBJECT_NOT_FOUND;
        };
        self.allocated_vram = self.allocated_vram.saturating_sub(removed.vram_bytes);
        self.cpu_mappings.retain(|_, m| m.h_memory != h_object);
        self.dma_mappings
            .retain(|m| m.h_memory != h_object && m.h_dma != h_object);

        let children: Vec<u32> = self
            .objects
            .iter()
            .filter_map(|((c, h), obj)| (*c == h_client && obj.parent == h_object).then_some(*h))
            .collect();
        for child in children {
            let _ = self.free_object_recursive(h_client, child);
        }
        NvStatus::OK
    }

    fn handle_subdevice_control(&self, cmd: u32, params: &mut [u8]) -> NvStatus {
        match cmd {
            CMD_GPU_GET_NAME_STRING => {
                if params.len() < CtrlGpuNameString::SIZE {
                    return NvStatus::INVALID_PARAM_STRUCT;
                }
                let Ok(mut s) = CtrlGpuNameString::from_bytes(&params[..CtrlGpuNameString::SIZE])
                else {
                    return NvStatus::INVALID_PARAM_STRUCT;
                };
                if s.flags != 0 {
                    return NvStatus::INVALID_ARGUMENT;
                }
                s.set_ascii(self.config.gpu_name);
                let _ = s.to_bytes(&mut params[..CtrlGpuNameString::SIZE]);
                NvStatus::OK
            }
            CMD_GPU_GET_SHORT_NAME_STRING => {
                if params.len() < CtrlGpuShortNameString::SIZE {
                    return NvStatus::INVALID_PARAM_STRUCT;
                }
                let mut s = CtrlGpuShortNameString::default();
                s.set_ascii(self.config.short_name);
                let _ = s.to_bytes(&mut params[..CtrlGpuShortNameString::SIZE]);
                NvStatus::OK
            }
            CMD_MC_GET_ARCH_INFO => {
                if params.len() < CtrlMcArchInfo::SIZE {
                    return NvStatus::INVALID_PARAM_STRUCT;
                }
                let s = CtrlMcArchInfo {
                    architecture: self.config.architecture,
                    implementation: self.config.implementation,
                    revision: self.config.revision_id,
                    subrevision: 0,
                    _pad: [0; 3],
                };
                let _ = s.to_bytes(&mut params[..CtrlMcArchInfo::SIZE]);
                NvStatus::OK
            }
            CMD_MC_GET_MANUFACTURER => {
                if params.len() < 4 {
                    return NvStatus::INVALID_PARAM_STRUCT;
                }
                params[0..4].copy_from_slice(&(self.config.vendor_id as u32).to_le_bytes());
                NvStatus::OK
            }
            CMD_BUS_GET_PCI_INFO => {
                if params.len() < CtrlBusPciInfo::SIZE {
                    return NvStatus::INVALID_PARAM_STRUCT;
                }
                let combined_id =
                    ((self.config.device_id as u32) << 16) | (self.config.vendor_id as u32);
                let s = CtrlBusPciInfo {
                    pci_device_id: combined_id,
                    pci_sub_system_id: self.config.subsystem_id,
                    pci_revision_id: self.config.revision_id,
                    pci_ext_device_id: self.config.device_id as u32,
                };
                let _ = s.to_bytes(&mut params[..CtrlBusPciInfo::SIZE]);
                NvStatus::OK
            }
            CMD_FB_GET_INFO_V2 => {
                if params.len() < CtrlFbGetInfoV2::SIZE {
                    return NvStatus::INVALID_PARAM_STRUCT;
                }
                let Ok(mut fb) = CtrlFbGetInfoV2::from_bytes(&params[..CtrlFbGetInfoV2::SIZE])
                else {
                    return NvStatus::INVALID_PARAM_STRUCT;
                };
                let count = fb.fb_info_list_size as usize;
                if count > nvd_uapi::FB_INFO_MAX_LIST_SIZE {
                    return NvStatus::INVALID_ARGUMENT;
                }
                let total_kib = (self.config.vram_bytes / 1024) as u32;
                let reserved_kib = 32 * 1024u32;
                let heap_kib = total_kib.saturating_sub(reserved_kib);
                let used_kib = (self.allocated_vram / 1024) as u32;
                let free_kib = heap_kib.saturating_sub(used_kib);
                let bar1_kib = (self.config.bar1_size / 1024) as u32;

                for entry in &mut fb.fb_info_list[..count] {
                    entry.data = match entry.index {
                        fb_info_index::BAR1_SIZE => bar1_kib,
                        fb_info_index::RAM_SIZE => total_kib,
                        fb_info_index::HEAP_SIZE => heap_kib,
                        fb_info_index::HEAP_FREE => free_kib,
                        fb_info_index::BUS_WIDTH => self.config.bus_width_bits,
                        fb_info_index::RAM_TYPE => 0x10, // GDDR6
                        _ => 0,
                    };
                }
                let _ = fb.to_bytes(&mut params[..CtrlFbGetInfoV2::SIZE]);
                NvStatus::OK
            }
            CMD_THERMAL_SYSTEM_EXECUTE_V2 => {
                if params.len() < thermal_exec_v2::SIZE {
                    return NvStatus::INVALID_PARAM_STRUCT;
                }
                let count = u32::from_le_bytes(params[20..24].try_into().unwrap()) as usize;
                for i in 0..count.min(thermal_exec_v2::MAX_INSTRUCTIONS) {
                    let base = 24 + 44 * i;
                    let opcode = u32::from_le_bytes(params[base + 8..base + 12].try_into().unwrap());
                    let arg = u32::from_le_bytes(params[base + 12..base + 16].try_into().unwrap());
                    if opcode == thermal_exec_v2::OPCODE_GET_CURRENT_TEMP && arg == 0 {
                        params[base..base + 4].copy_from_slice(&0u32.to_le_bytes()); // result = 0
                        params[base + 4..base + 8].copy_from_slice(&1u32.to_le_bytes()); // executed = 1
                        params[base + 16..base + 20]
                            .copy_from_slice(&self.config.temperature_c.to_le_bytes());
                    }
                }
                NvStatus::OK
            }
            CMD_PMGR_PWR_MONITOR_GET_STATUS => {
                if params.len() < power_ctrl::PWR_MONITOR_STATUS_SIZE {
                    return NvStatus::INVALID_PARAM_STRUCT;
                }
                params.fill(0);
                params[power_ctrl::PWR_MONITOR_TOTAL_GPU_MW_OFF
                    ..power_ctrl::PWR_MONITOR_TOTAL_GPU_MW_OFF + 4]
                    .copy_from_slice(&self.config.power_draw_mw.to_le_bytes());
                NvStatus::OK
            }
            CMD_PMGR_PWR_POLICY_IDX_LIMIT_ARB_OUTPUT_GET => {
                if params.len() < power_ctrl::PWR_LIMIT_GET_SIZE {
                    return NvStatus::INVALID_PARAM_STRUCT;
                }
                params[power_ctrl::PWR_LIMIT_MW_OFF..power_ctrl::PWR_LIMIT_MW_OFF + 4]
                    .copy_from_slice(&self.config.power_limit_mw.to_le_bytes());
                NvStatus::OK
            }
            CMD_CLK_GET_INFO_V2 => {
                if params.len() < clk_info_v2::SIZE {
                    return NvStatus::INVALID_PARAM_STRUCT;
                }
                let count = u32::from_le_bytes(params[4..8].try_into().unwrap()) as usize;
                if count == 0 || count > 31 {
                    return NvStatus::INVALID_ARGUMENT;
                }
                for i in 0..count {
                    let base = 8 + i * clk_info_v2::ENTRY_BYTES;
                    let dom = u32::from_le_bytes(params[base + 4..base + 8].try_into().unwrap());
                    let freq = match dom {
                        clk_info_v2::DOMAIN_GPC => self.config.gpc_clock_khz,
                        clk_info_v2::DOMAIN_MCLK => self.config.mem_clock_khz,
                        clk_info_v2::DOMAIN_XBAR => 1_200_000,
                        clk_info_v2::DOMAIN_SYS => 1_100_000,
                        _ => 0,
                    };
                    params[base + 8..base + 12].copy_from_slice(&freq.to_le_bytes());
                    params[base + 12..base + 16].copy_from_slice(&freq.to_le_bytes());
                }
                NvStatus::OK
            }
            CMD_PERF_GET_UTILIZATION_V2 => {
                if params.len() < perf_util_v2::SIZE {
                    return NvStatus::INVALID_PARAM_STRUCT;
                }
                params.fill(0);
                params[0..4].copy_from_slice(&2u32.to_le_bytes());
                params[4..8].copy_from_slice(&perf_util_v2::DOMAIN_GPU.to_le_bytes());
                params[8..12].copy_from_slice(&self.config.gpu_util_pct.to_le_bytes());
                params[20..24].copy_from_slice(&perf_util_v2::DOMAIN_MEM.to_le_bytes());
                params[24..28].copy_from_slice(&self.config.mem_util_pct.to_le_bytes());
                params[perf_util_v2::VALID_FLAG_OFF..perf_util_v2::VALID_FLAG_OFF + 4]
                    .copy_from_slice(&1u32.to_le_bytes());
                NvStatus::OK
            }
            _ => NvStatus::NOT_SUPPORTED,
        }
    }
}

impl RmTransport for MockTransport {
    fn mode_name(&self) -> &'static str {
        "mock"
    }

    fn card_info(&mut self) -> Result<Vec<CardInfo>, LibRmError> {
        let mut dev_name = [0u8; 10];
        dev_name[..7].copy_from_slice(b"nvidia0");
        Ok(vec![CardInfo {
            valid: 1,
            _pad0: [0; 3],
            pci_info: PciInfo {
                domain: self.config.domain,
                bus: self.config.bus,
                slot: self.config.slot,
                function: self.config.function,
                _pad: 0,
                vendor_id: self.config.vendor_id,
                device_id: self.config.device_id,
            },
            gpu_id: 0x0100,
            interrupt_line: 16,
            _pad1: 0,
            reg_address: self.config.bar0_address,
            reg_size: self.config.bar0_size,
            fb_address: self.config.bar1_address,
            fb_size: self.config.fb_size_compat(),
            minor_number: 0,
            dev_name,
            _pad2: [0; 2],
        }])
    }

    fn negotiate_version(&mut self, req: &mut RmApiVersion) -> Result<(), LibRmError> {
        let ver = req.version_str();
        let recognized = ver.as_bytes() == DRIVER_VERSION || ver.starts_with("580.") || req.cmd == b'2' as u32;
        if recognized {
            req.reply = NV_RM_API_VERSION_REPLY_RECOGNIZED;
            let mut out = [0u8; 64];
            out[..DRIVER_VERSION.len()].copy_from_slice(DRIVER_VERSION);
            req.version_string = out;
            self.version_negotiated = true;
        } else {
            req.reply = NV_RM_API_VERSION_REPLY_UNRECOGNIZED;
        }
        Ok(())
    }

    fn rm_alloc(&mut self, req: &mut RmAlloc, params: &mut [u8]) -> Result<(), LibRmError> {
        req.params_size = params.len() as u32;
        if req.class == CLASS_ROOT_CLIENT || req.class == 0 || req.class == 1 {
            let h = self.alloc_handle(req.h_new, 0)?;
            self.clients.insert(h, ());
            req.h_root = h;
            req.h_new = h;
            req.class = CLASS_ROOT_CLIENT;
            req.status = NvStatus::OK.0;
            return Ok(());
        }

        if !self.clients.contains_key(&req.h_root) {
            req.status = NvStatus::INVALID_CLIENT.0;
            return Ok(());
        }
        let parent_ok = req.h_parent == req.h_root
            || self.objects.contains_key(&(req.h_root, req.h_parent));
        if !parent_ok {
            req.status = NvStatus::INVALID_OBJECT_PARENT.0;
            return Ok(());
        }

        let new_handle = match self.alloc_handle(req.h_new, req.h_root) {
            Ok(h) => h,
            Err(st) => {
                req.status = st.0;
                return Ok(());
            }
        };

        let mut vram_bytes = 0u64;
        let mut alloc_size = 0u64;
        let mut submit_token = 0;

        match req.class {
            CLASS_DEVICE => {
                if params.len() < 56 {
                    req.status = NvStatus::INVALID_ARGUMENT.0;
                    return Ok(());
                }
            }
            CLASS_SUBDEVICE => {
                if !params.is_empty() && params.len() < 4 {
                    req.status = NvStatus::INVALID_ARGUMENT.0;
                    return Ok(());
                }
            }
            CLASS_BINARY_API | CLASS_TURING_USERMODE_A => {}
            CLASS_VASPACE_FERMI => {
                if params.len() < 56 {
                    req.status = NvStatus::INVALID_PARAM_STRUCT.0;
                    return Ok(());
                }
            }
            CLASS_MEMORY_LOCAL_USER => {
                if params.len() < NvMemoryAllocParams::SIZE {
                    req.status = NvStatus::INVALID_PARAM_STRUCT.0;
                    return Ok(());
                }
                let mut mp = NvMemoryAllocParams::from_bytes(&params[..NvMemoryAllocParams::SIZE])?;
                let sz = mp.size.max(4096);
                if self.allocated_vram.saturating_add(sz) > self.config.vram_bytes {
                    req.status = NvStatus::NO_MEMORY.0;
                    return Ok(());
                }
                mp.offset = self.allocated_vram;
                mp.limit = sz - 1;
                let _ = mp.to_bytes(&mut params[..NvMemoryAllocParams::SIZE]);
                vram_bytes = sz;
                alloc_size = sz;
                self.allocated_vram += sz;
            }
            CLASS_MEMORY_SYSTEM => {
                if params.len() < NvMemoryAllocParams::SIZE {
                    req.status = NvStatus::INVALID_PARAM_STRUCT.0;
                    return Ok(());
                }
                let mut mp = NvMemoryAllocParams::from_bytes(&params[..NvMemoryAllocParams::SIZE])?;
                let sz = mp.size.max(4096);
                mp.limit = sz - 1;
                let _ = mp.to_bytes(&mut params[..NvMemoryAllocParams::SIZE]);
                alloc_size = sz;
            }
            CLASS_MEMORY_VIRTUAL | CLASS_MEMORY_VIRTUAL_NV50 => {
                if params.len() < NvMemoryAllocParams::SIZE {
                    req.status = NvStatus::INVALID_PARAM_STRUCT.0;
                    return Ok(());
                }
                let mut mp = NvMemoryAllocParams::from_bytes(&params[..NvMemoryAllocParams::SIZE])?;
                let sz = mp.size.max(4096);
                mp.offset = self.next_gpu_va;
                mp.limit = sz - 1;
                self.next_gpu_va += (sz + 0xffff) & !0xffff;
                let _ = mp.to_bytes(&mut params[..NvMemoryAllocParams::SIZE]);
                alloc_size = sz;
            }
            CLASS_KEPLER_CHANNEL_GROUP_A | CLASS_FERMI_CONTEXT_SHARE_A => {}
            CLASS_TURING_CHANNEL_GPFIFO_A => {
                if params.len() < NvChannelAllocParams::SIZE {
                    req.status = NvStatus::INVALID_ARGUMENT.0;
                    return Ok(());
                }
                let mut ch = NvChannelAllocParams::from_bytes(&params[..NvChannelAllocParams::SIZE])?;
                // Match RM's parent rule; passing the TSG's VASpace again on
                // its child channel is invalid (core/rmapi/channel.rs).
                if ch.h_va_space != 0 && self.objects.get(&(req.h_root, req.h_parent))
                    .is_some_and(|parent| parent.class == CLASS_KEPLER_CHANNEL_GROUP_A) {
                    req.status = NvStatus::INVALID_ARGUMENT.0;
                    return Ok(());
                }
                // TU106 USERD must live in VRAM; enforce this when the caller
                // provides backing so Metal's mock cannot hide a sysmem USERD.
                if ch.h_userd_memory[0] != 0 && !self.objects.get(&(req.h_root, ch.h_userd_memory[0]))
                    .is_some_and(|memory| memory.class == CLASS_MEMORY_LOCAL_USER) {
                    req.status = NvStatus::INVALID_ARGUMENT.0;
                    return Ok(());
                }
                ch.cid = self.next_cid;
                // Synthetic mock value, deliberately different from CID so the
                // Metal tests detect use of CID instead of the control reply.
                submit_token = 0x005a_0000 | ch.cid;
                self.next_cid += 1;
                let _ = ch.to_bytes(&mut params[..NvChannelAllocParams::SIZE]);
                alloc_size = 4096;
            }
            CLASS_TURING_A | CLASS_TURING_COMPUTE_A | CLASS_TURING_DMA_COPY_A => {}
            CLASS_EVENT | CLASS_EVENT_OS_EVENT => {}
            _ => {
                req.status = NvStatus::INVALID_CLASS.0;
                return Ok(());
            }
        }

        self.objects.insert(
            (req.h_root, new_handle),
            MockObject {
                parent: req.h_parent,
                class: req.class,
                vram_bytes,
                alloc_size,
                submit_token,
            },
        );
        req.h_new = new_handle;
        req.status = NvStatus::OK.0;
        Ok(())
    }

    fn rm_free(&mut self, req: &mut RmFree) -> Result<(), LibRmError> {
        req.status = self.free_object_recursive(req.h_root, req.h_object).0;
        Ok(())
    }

    fn rm_control(&mut self, req: &mut RmControl, params: &mut [u8]) -> Result<(), LibRmError> {
        req.params_size = params.len() as u32;
        if params.len() + RmControl::SIZE > nvd_uapi::IOKIT_MAX_INLINE_STRUCT {
            self.ool_control_count += 1;
        }
        if !self.clients.contains_key(&req.h_client) {
            req.status = NvStatus::INVALID_CLIENT.0;
            return Ok(());
        }
        let class = if req.h_object == req.h_client {
            CLASS_ROOT_CLIENT
        } else if let Some(obj) = self.objects.get(&(req.h_client, req.h_object)) {
            obj.class
        } else {
            req.status = NvStatus::OBJECT_NOT_FOUND.0;
            return Ok(());
        };

        req.status = match class {
            // Wire sizes from core/nv-core/src/rmapi/channel.rs. This mock
            // validates command routing; it does not simulate a GPU scheduler.
            CLASS_KEPLER_CHANNEL_GROUP_A if req.cmd == nvd_uapi::CMD_TSG_GPFIFO_SCHEDULE => {
                if params.len() < 3 {
                    NvStatus::INVALID_PARAM_STRUCT.0
                } else {
                    NvStatus::OK.0
                }
            }
            CLASS_TURING_CHANNEL_GPFIFO_A
                if req.cmd == nvd_uapi::CMD_GPFIFO_GET_WORK_SUBMIT_TOKEN =>
            {
                if params.len() < 4 {
                    NvStatus::INVALID_PARAM_STRUCT.0
                } else {
                    let object = &self.objects[&(req.h_client, req.h_object)];
                    params[..4].copy_from_slice(&object.submit_token.to_le_bytes());
                    NvStatus::OK.0
                }
            }
            CLASS_SUBDEVICE => self.handle_subdevice_control(req.cmd, params).0,
            CLASS_DEVICE => match req.cmd {
                CMD_GPU_NUM_SUBDEVICES => {
                    if params.len() < 4 {
                        NvStatus::INVALID_PARAM_STRUCT.0
                    } else {
                        params[0..4].copy_from_slice(&1u32.to_le_bytes());
                        NvStatus::OK.0
                    }
                }
                _ => NvStatus::NOT_SUPPORTED.0,
            },
            _ => NvStatus::NOT_SUPPORTED.0,
        };
        Ok(())
    }

    fn rm_map_memory(&mut self, req: &mut RmMapMemory) -> Result<MapMemoryResult, LibRmError> {
        if !self.clients.contains_key(&req.h_client) {
            req.status = NvStatus::INVALID_CLIENT.0;
            return Ok(MapMemoryResult::default());
        }
        let Some(obj) = self.objects.get(&(req.h_client, req.h_memory)).cloned() else {
            req.status = NvStatus::OBJECT_NOT_FOUND.0;
            return Ok(MapMemoryResult::default());
        };
        let len = if req.length == 0 {
            obj.alloc_size.max(4096)
        } else {
            req.length
        };
        let len_usize = usize::try_from(len).map_err(|_| LibRmError::InvalidArgument("map length overflow"))?;
        let mut backing = vec![0u8; len_usize].into_boxed_slice();
        let va = backing.as_mut_ptr() as u64;
        let cookie = self.next_cookie;
        self.next_cookie += 1;
        let address_key = va;
        let out_flags = if obj.class == CLASS_MEMORY_LOCAL_USER {
            (map_out_flags::CACHE_WRITECOMBINE | map_out_flags::APERTURE_VRAM) as u64
        } else if obj.class == CLASS_TURING_USERMODE_A || obj.class == CLASS_TURING_CHANNEL_GPFIFO_A {
            (map_out_flags::CACHE_INHIBIT | map_out_flags::APERTURE_REG) as u64
        } else {
            map_out_flags::CACHE_DEFAULT as u64
        };

        self.cpu_mappings.insert(
            address_key,
            MockCpuMapping {
                h_memory: req.h_memory,
                _backing: backing,
            },
        );
        req.p_linear_address = address_key;
        req.status = NvStatus::OK.0;

        Ok(MapMemoryResult {
            scalars: RmMapMemoryScalars {
                map_cookie: cookie as u64,
                out_address_key: address_key,
                actual_len: len,
                out_flags,
            },
            virtual_address: va,
            mapped_size: len,
        })
    }

    fn rm_unmap_memory(&mut self, req: &mut RmUnmapMemory) -> Result<(), LibRmError> {
        if !self.clients.contains_key(&req.h_client) {
            req.status = NvStatus::INVALID_CLIENT.0;
            return Ok(());
        }
        if self.cpu_mappings.remove(&req.p_linear_address).is_some() {
            req.status = NvStatus::OK.0;
        } else {
            req.status = NvStatus::OBJECT_NOT_FOUND.0;
        }
        Ok(())
    }

    fn rm_map_memory_dma(&mut self, req: &mut RmMapMemoryDma) -> Result<(), LibRmError> {
        if !self.clients.contains_key(&req.h_client) {
            req.status = NvStatus::INVALID_CLIENT.0;
            return Ok(());
        }
        let Some(mem) = self.objects.get(&(req.h_client, req.h_memory)).cloned() else {
            req.status = NvStatus::OBJECT_NOT_FOUND.0;
            return Ok(());
        };
        let size = if req.length == 0 {
            mem.alloc_size.max(4096)
        } else {
            req.length
        };
        let va = if req.dma_offset != 0 {
            req.dma_offset
        } else {
            let assigned = self.next_gpu_va;
            self.next_gpu_va += (size + 0xffff) & !0xffff;
            assigned
        };
        req.dma_offset = va;
        req.status = NvStatus::OK.0;
        self.dma_mappings.push(MockDmaMapping {
            h_dma: req.h_dma,
            h_memory: req.h_memory,
            dma_offset: va,
        });
        Ok(())
    }

    fn rm_unmap_memory_dma(&mut self, req: &mut RmUnmapMemoryDma) -> Result<(), LibRmError> {
        if !self.clients.contains_key(&req.h_client) {
            req.status = NvStatus::INVALID_CLIENT.0;
            return Ok(());
        }
        if let Some(pos) = self.dma_mappings.iter().position(|m| {
            m.h_dma == req.h_dma && m.h_memory == req.h_memory && m.dma_offset == req.dma_offset
        }) {
            self.dma_mappings.swap_remove(pos);
            req.status = NvStatus::OK.0;
        } else {
            req.status = NvStatus::OBJECT_NOT_FOUND.0;
        }
        Ok(())
    }

    fn rm_dup_object(&mut self, req: &mut RmDupObject) -> Result<(), LibRmError> {
        if !self.clients.contains_key(&req.h_client) || !self.clients.contains_key(&req.h_client_src)
        {
            req.status = NvStatus::INVALID_CLIENT.0;
            return Ok(());
        }
        let Some(src) = self.objects.get(&(req.h_client_src, req.h_object_src)).cloned() else {
            req.status = NvStatus::OBJECT_NOT_FOUND.0;
            return Ok(());
        };
        let dst_h = match self.alloc_handle(req.h_object, req.h_client) {
            Ok(h) => h,
            Err(st) => {
                req.status = st.0;
                return Ok(());
            }
        };
        self.objects.insert(
            (req.h_client, dst_h),
            MockObject {
                parent: req.h_parent,
                class: src.class,
                vram_bytes: 0,
                alloc_size: src.alloc_size,
                submit_token: src.submit_token,
            },
        );
        req.h_object = dst_h;
        req.status = NvStatus::OK.0;
        Ok(())
    }

    fn rm_share_object(&mut self, req: &mut RmShareObject) -> Result<(), LibRmError> {
        if !self.clients.contains_key(&req.h_client) {
            req.status = NvStatus::INVALID_CLIENT.0;
            return Ok(());
        }
        if !self.objects.contains_key(&(req.h_client, req.h_object)) {
            req.status = NvStatus::OBJECT_NOT_FOUND.0;
            return Ok(());
        }
        req.status = NvStatus::OK.0;
        Ok(())
    }

    fn alloc_os_event(&mut self, req: &mut AllocOsEvent) -> Result<(), LibRmError> {
        let id = if req.fd != 0 {
            req.fd
        } else {
            let v = self.next_event_id;
            self.next_event_id += 1;
            v
        };
        req.fd = id;
        self.os_events.insert((req.h_client, id), ());
        req.status = NvStatus::OK.0;
        Ok(())
    }

    fn free_os_event(&mut self, req: &mut FreeOsEvent) -> Result<(), LibRmError> {
        if self.os_events.remove(&(req.h_client, req.fd)).is_some() {
            req.status = NvStatus::OK.0;
        } else {
            req.status = NvStatus::INVALID_EVENT.0;
        }
        Ok(())
    }

    fn rm_get_event_data(
        &mut self,
        req: &mut RmGetEventData,
        payload: &mut [u8],
    ) -> Result<usize, LibRmError> {
        let Some(ev) = self.pending_events.pop_front() else {
            req.more_events = 0;
            req.status = NvStatus::OBJECT_NOT_FOUND.0;
            return Ok(0);
        };
        let n = ev.len().min(payload.len());
        payload[..n].copy_from_slice(&ev[..n]);
        req.more_events = u32::from(!self.pending_events.is_empty());
        req.status = NvStatus::OK.0;
        Ok(n)
    }
}

trait MockFbSizeCompat {
    fn fb_size_compat(&self) -> u64;
}

impl MockFbSizeCompat for MockGpuConfig {
    fn fb_size_compat(&self) -> u64 {
        self.vram_bytes
    }
}
