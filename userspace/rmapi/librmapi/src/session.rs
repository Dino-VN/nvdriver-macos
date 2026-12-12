//! High-level safe Rust API (`RmSession`) on top of [`RmTransport`].

use crate::error::LibRmError;
use crate::mock::{MockGpuConfig, MockTransport};
use crate::transport::RmTransport;
use nvd_uapi::{
    clk_info_v2, fb_info_index, mem_attr, perf_util_v2, power_ctrl, thermal_exec_v2,
    AllocOsEvent, CardInfo, CtrlBusPciInfo, CtrlFbGetInfoV2, CtrlGpuNameString,
    CtrlGpuShortNameString, CtrlMcArchInfo, FreeOsEvent, Nv0080AllocParams, Nv2080AllocParams,
    NvChannelAllocParams, NvChannelGroupAllocParams, NvMemoryAllocParams, NvStatus,
    NvVaspaceAllocParams, RmAlloc, RmApiVersion, RmControl, RmDupObject, RmFree, RmGetEventData,
    RmMapMemory, RmMapMemoryDma, RmShareObject, RmUnmapMemory, RmUnmapMemoryDma, WireStruct,
    CLASS_MEMORY_LOCAL_USER, CLASS_MEMORY_SYSTEM, CLASS_MEMORY_VIRTUAL, CLASS_ROOT_CLIENT,
    CLASS_DEVICE, CLASS_KEPLER_CHANNEL_GROUP_A, CLASS_SUBDEVICE, CLASS_TURING_CHANNEL_GPFIFO_A,
    CLASS_VASPACE_FERMI, CMD_BUS_GET_PCI_INFO, CMD_CLK_GET_INFO_V2, CMD_FB_GET_INFO_V2,
    CMD_GPU_GET_NAME_STRING, CMD_GPU_GET_SHORT_NAME_STRING, CMD_MC_GET_ARCH_INFO,
    CMD_PERF_GET_UTILIZATION_V2, CMD_PMGR_PWR_MONITOR_GET_STATUS,
    CMD_PMGR_PWR_POLICY_IDX_LIMIT_ARB_OUTPUT_GET, CMD_THERMAL_SYSTEM_EXECUTE_V2, DRIVER_VERSION,
};

#[cfg(target_os = "macos")]
use crate::iokit::IokitTransport;

/// Summary of framebuffer / VRAM geometry queried from `0x2080_1303`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FbSummary {
    pub total_vram_kib: u32,
    pub heap_vram_kib: u32,
    pub free_vram_kib: u32,
    pub bar1_kib: u32,
    pub bus_width_bits: u32,
    pub ram_type: u32,
}

impl FbSummary {
    pub fn total_mib(&self) -> u64 {
        u64::from(self.total_vram_kib) / 1024
    }

    pub fn used_mib(&self) -> u64 {
        u64::from(self.total_vram_kib.saturating_sub(self.free_vram_kib)) / 1024
    }

    pub fn free_mib(&self) -> u64 {
        u64::from(self.free_vram_kib) / 1024
    }
}

/// CPU-visible mapping returned by [`RmSession::map_memory`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MappedMemory {
    pub h_device: u32,
    pub h_memory: u32,
    pub virtual_address: u64,
    pub address_key: u64,
    pub length: u64,
    pub map_cookie: u32,
    pub out_flags: u32,
}

/// Complete telemetry snapshot collected via RM API (`CardInfo` + `NV2080_CTRL_*`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuTelemetry {
    pub index: usize,
    pub name: String,
    pub short_name: String,
    pub arch_name: String,
    pub architecture: u32,
    pub implementation: u32,
    pub domain: u32,
    pub bus: u8,
    pub slot: u8,
    pub function: u8,
    pub vendor_id: u16,
    pub device_id: u16,
    pub fb: FbSummary,
    pub temperature_c: Option<u32>,
    pub power_draw_mw: Option<u32>,
    pub power_limit_mw: Option<u32>,
    pub gpc_clock_khz: Option<u32>,
    pub mem_clock_khz: Option<u32>,
    pub gpu_util_pct: Option<u32>,
    pub mem_util_pct: Option<u32>,
}

/// High-level safe RM client session bound to any [`RmTransport`].
pub struct RmSession<T: RmTransport> {
    transport: T,
    h_client: Option<u32>,
    next_client_handle: u32,
}

impl RmSession<MockTransport> {
    /// Opens an offline simulation session for RTX 2060 TU106.
    pub fn connect_mock() -> Self {
        Self::new(MockTransport::new(MockGpuConfig::rtx_2060_tu106()))
    }
}

#[cfg(target_os = "macos")]
impl RmSession<IokitTransport> {
    /// Opens a live IOKit session to `NVDCore` (`NVDUserClient`).
    pub fn connect_live() -> Result<Self, LibRmError> {
        Ok(Self::new(IokitTransport::open()?))
    }
}

impl<T: RmTransport> RmSession<T> {
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            h_client: None,
            next_client_handle: 0x0001_0001,
        }
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }

    pub fn mode_name(&self) -> &'static str {
        self.transport.mode_name()
    }

    pub fn client_handle(&self) -> Option<u32> {
        self.h_client
    }

    fn require_client(&self) -> Result<u32, LibRmError> {
        self.h_client
            .ok_or(LibRmError::InvalidArgument("root client not allocated; call alloc_root first"))
    }

    fn alloc_user_handle(&mut self) -> u32 {
        let h = self.next_client_handle;
        self.next_client_handle = self.next_client_handle.wrapping_add(1).max(0x0001_0001);
        h
    }

    pub fn card_info(&mut self) -> Result<Vec<CardInfo>, LibRmError> {
        self.transport.card_info()
    }

    pub fn negotiate_version(&mut self, version: &[u8]) -> Result<RmApiVersion, LibRmError> {
        let mut req = RmApiVersion::with_version(version);
        self.transport.negotiate_version(&mut req)?;
        Ok(req)
    }

    /// Negotiates [`DRIVER_VERSION`] (`"580.178.04"`).
    pub fn negotiate_default_version(&mut self) -> Result<RmApiVersion, LibRmError> {
        self.negotiate_version(DRIVER_VERSION)
    }

    /// Allocates an `NV01_ROOT_CLIENT` (`0x41`) handle and stores it as this session's root client.
    pub fn alloc_root(&mut self) -> Result<u32, LibRmError> {
        let requested = self.alloc_user_handle();
        let mut req = RmAlloc {
            h_root: requested,
            h_parent: 0,
            h_new: requested,
            class: CLASS_ROOT_CLIENT,
            ..Default::default()
        };
        self.transport.rm_alloc(&mut req, &mut [])?;
        let st = NvStatus(req.status);
        if !st.is_ok() {
            return Err(LibRmError::RmStatus(st));
        }
        self.h_client = Some(req.h_new);
        Ok(req.h_new)
    }

    /// Allocates `NV01_DEVICE_0` (`0x80`) under the root client.
    pub fn alloc_device(&mut self, device_id: u32) -> Result<u32, LibRmError> {
        let h_client = self.require_client()?;
        let h_new = self.alloc_user_handle();
        let dev_params = Nv0080AllocParams {
            device_id,
            h_client_share: h_client,
            ..Default::default()
        };
        let mut raw = [0u8; Nv0080AllocParams::SIZE];
        dev_params.to_bytes(&mut raw)?;
        let mut req = RmAlloc {
            h_root: h_client,
            h_parent: h_client,
            h_new,
            class: CLASS_DEVICE,
            ..Default::default()
        };
        self.transport.rm_alloc(&mut req, &mut raw)?;
        let st = NvStatus(req.status);
        if !st.is_ok() {
            return Err(LibRmError::RmStatus(st));
        }
        Ok(req.h_new)
    }

    /// Allocates `NV20_SUBDEVICE_0` (`0x2080`) under `h_device`.
    pub fn alloc_subdevice(&mut self, h_device: u32, subdevice_id: u32) -> Result<u32, LibRmError> {
        let h_client = self.require_client()?;
        let h_new = self.alloc_user_handle();
        let sub_params = Nv2080AllocParams {
            sub_device_id: subdevice_id,
        };
        let mut raw = [0u8; Nv2080AllocParams::SIZE];
        sub_params.to_bytes(&mut raw)?;
        let mut req = RmAlloc {
            h_root: h_client,
            h_parent: h_device,
            h_new,
            class: CLASS_SUBDEVICE,
            ..Default::default()
        };
        self.transport.rm_alloc(&mut req, &mut raw)?;
        let st = NvStatus(req.status);
        if !st.is_ok() {
            return Err(LibRmError::RmStatus(st));
        }
        Ok(req.h_new)
    }

    /// Allocates `FERMI_VASPACE_A` (`0x90f1`) under `h_device`.
    pub fn alloc_vaspace(
        &mut self,
        h_device: u32,
        params: &NvVaspaceAllocParams,
    ) -> Result<u32, LibRmError> {
        let h_client = self.require_client()?;
        let h_new = self.alloc_user_handle();
        let mut raw = [0u8; NvVaspaceAllocParams::SIZE];
        params.to_bytes(&mut raw)?;
        let mut req = RmAlloc {
            h_root: h_client,
            h_parent: h_device,
            h_new,
            class: CLASS_VASPACE_FERMI,
            ..Default::default()
        };
        self.transport.rm_alloc(&mut req, &mut raw)?;
        let st = NvStatus(req.status);
        if !st.is_ok() {
            return Err(LibRmError::RmStatus(st));
        }
        Ok(req.h_new)
    }

    /// Allocates memory (`0x40` VRAM, `0x3e` sysmem, `0x70` / `0x50a0` virtual).
    pub fn alloc_memory(
        &mut self,
        h_device: u32,
        class: u32,
        params: &mut NvMemoryAllocParams,
    ) -> Result<u32, LibRmError> {
        let h_client = self.require_client()?;
        if params.owner == 0 {
            params.owner = h_client;
        }
        let h_new = self.alloc_user_handle();
        let mut raw = [0u8; NvMemoryAllocParams::SIZE];
        params.to_bytes(&mut raw)?;
        let mut req = RmAlloc {
            h_root: h_client,
            h_parent: h_device,
            h_new,
            class,
            ..Default::default()
        };
        self.transport.rm_alloc(&mut req, &mut raw)?;
        let st = NvStatus(req.status);
        if !st.is_ok() {
            return Err(LibRmError::RmStatus(st));
        }
        *params = NvMemoryAllocParams::from_bytes(&raw)?;
        Ok(req.h_new)
    }

    /// Convenience helper allocating contiguous VRAM (`CLASS_MEMORY_LOCAL_USER` `0x40`).
    pub fn alloc_vram(&mut self, h_device: u32, size: u64) -> Result<(u32, NvMemoryAllocParams), LibRmError> {
        let mut params = NvMemoryAllocParams {
            size,
            alignment: 0x1_0000,
            attr: mem_attr::LOCATION_VIDMEM
                | mem_attr::PHYSICALITY_CONTIGUOUS
                | mem_attr::COHERENCY_WRITE_COMBINE,
            ..Default::default()
        };
        let handle = self.alloc_memory(h_device, CLASS_MEMORY_LOCAL_USER, &mut params)?;
        Ok((handle, params))
    }

    /// Convenience helper allocating host system memory (`CLASS_MEMORY_SYSTEM` `0x3e`).
    pub fn alloc_sysmem(&mut self, h_device: u32, size: u64) -> Result<(u32, NvMemoryAllocParams), LibRmError> {
        let mut params = NvMemoryAllocParams {
            size,
            alignment: 0x1000,
            attr: mem_attr::LOCATION_PCI | mem_attr::COHERENCY_CACHED,
            ..Default::default()
        };
        let handle = self.alloc_memory(h_device, CLASS_MEMORY_SYSTEM, &mut params)?;
        Ok((handle, params))
    }

    /// Convenience helper allocating a GPU virtual reservation (`CLASS_MEMORY_VIRTUAL` `0x70`).
    pub fn alloc_virtual_memory(
        &mut self,
        h_device: u32,
        h_va_space: u32,
        size: u64,
    ) -> Result<(u32, NvMemoryAllocParams), LibRmError> {
        let mut params = NvMemoryAllocParams {
            size,
            alignment: 0x1_0000,
            flags: nvd_uapi::mem_flags::ALLOC_VIRTUAL,
            h_va_space,
            ..Default::default()
        };
        let handle = self.alloc_memory(h_device, CLASS_MEMORY_VIRTUAL, &mut params)?;
        Ok((handle, params))
    }

    /// Allocates a TSG (`KEPLER_CHANNEL_GROUP_A` `0xa06c`).
    pub fn alloc_channel_group(
        &mut self,
        h_device: u32,
        params: &NvChannelGroupAllocParams,
    ) -> Result<u32, LibRmError> {
        let h_client = self.require_client()?;
        let h_new = self.alloc_user_handle();
        let mut raw = [0u8; NvChannelGroupAllocParams::SIZE];
        params.to_bytes(&mut raw)?;
        let mut req = RmAlloc {
            h_root: h_client,
            h_parent: h_device,
            h_new,
            class: CLASS_KEPLER_CHANNEL_GROUP_A,
            ..Default::default()
        };
        self.transport.rm_alloc(&mut req, &mut raw)?;
        let st = NvStatus(req.status);
        if !st.is_ok() {
            return Err(LibRmError::RmStatus(st));
        }
        Ok(req.h_new)
    }

    /// Allocates a GPFIFO channel (`TURING_CHANNEL_GPFIFO_A` `0xc46f` by default).
    pub fn alloc_channel(
        &mut self,
        h_parent: u32,
        class: Option<u32>,
        params: &mut NvChannelAllocParams,
    ) -> Result<u32, LibRmError> {
        let h_client = self.require_client()?;
        let h_new = self.alloc_user_handle();
        let mut raw = [0u8; NvChannelAllocParams::SIZE];
        params.to_bytes(&mut raw)?;
        let mut req = RmAlloc {
            h_root: h_client,
            h_parent,
            h_new,
            class: class.unwrap_or(CLASS_TURING_CHANNEL_GPFIFO_A),
            ..Default::default()
        };
        self.transport.rm_alloc(&mut req, &mut raw)?;
        let st = NvStatus(req.status);
        if !st.is_ok() {
            return Err(LibRmError::RmStatus(st));
        }
        *params = NvChannelAllocParams::from_bytes(&raw)?;
        Ok(req.h_new)
    }

    /// Allocates a raw RM object of any class.
    pub fn alloc_object(
        &mut self,
        h_parent: u32,
        class: u32,
        params: &mut [u8],
    ) -> Result<u32, LibRmError> {
        let h_client = self.require_client()?;
        let h_new = self.alloc_user_handle();
        let mut req = RmAlloc {
            h_root: h_client,
            h_parent,
            h_new,
            class,
            ..Default::default()
        };
        self.transport.rm_alloc(&mut req, params)?;
        let st = NvStatus(req.status);
        if !st.is_ok() {
            return Err(LibRmError::RmStatus(st));
        }
        Ok(req.h_new)
    }

    /// Executes an RM control call (`0x2a`).
    pub fn rm_control(
        &mut self,
        h_object: u32,
        cmd: u32,
        flags: u32,
        params: &mut [u8],
    ) -> Result<(), LibRmError> {
        let h_client = self.require_client()?;
        let mut req = RmControl {
            h_client,
            h_object,
            cmd,
            flags,
            params: 0,
            params_size: params.len() as u32,
            status: 0,
        };
        self.transport.rm_control(&mut req, params)?;
        let st = NvStatus(req.status);
        if !st.is_ok() {
            return Err(LibRmError::RmStatus(st));
        }
        Ok(())
    }

    /// Frees an RM object handle (`0x29`).
    pub fn rm_free(&mut self, h_parent: u32, h_object: u32) -> Result<(), LibRmError> {
        let h_client = self.require_client()?;
        let mut req = RmFree {
            h_root: h_client,
            h_parent,
            h_object,
            status: 0,
        };
        self.transport.rm_free(&mut req)?;
        let st = NvStatus(req.status);
        if !st.is_ok() {
            return Err(LibRmError::RmStatus(st));
        }
        if h_object == h_client {
            self.h_client = None;
        }
        Ok(())
    }

    /// Maps an RM memory or channel object into CPU virtual memory (`0x4e` + `IOConnectMapMemory64`).
    pub fn map_memory(
        &mut self,
        h_device: u32,
        h_memory: u32,
        offset: u64,
        length: u64,
        flags: u32,
    ) -> Result<MappedMemory, LibRmError> {
        let h_client = self.require_client()?;
        let mut req = RmMapMemory {
            h_client,
            h_device,
            h_memory,
            _pad0: 0,
            offset,
            length,
            p_linear_address: 0,
            status: 0,
            flags,
            fd: -1,
            _pad1: 0,
        };
        let res = self.transport.rm_map_memory(&mut req)?;
        let st = NvStatus(req.status);
        if !st.is_ok() {
            return Err(LibRmError::RmStatus(st));
        }
        Ok(MappedMemory {
            h_device,
            h_memory,
            virtual_address: res.virtual_address,
            address_key: res.scalars.out_address_key,
            length: res.mapped_size,
            map_cookie: res.scalars.map_cookie as u32,
            out_flags: res.scalars.out_flags as u32,
        })
    }

    /// Unmaps a CPU mapping created with [`RmSession::map_memory`].
    pub fn unmap_memory(&mut self, mapped: MappedMemory) -> Result<(), LibRmError> {
        let h_client = self.require_client()?;
        let mut req = RmUnmapMemory {
            h_client,
            h_device: mapped.h_device,
            h_memory: mapped.h_memory,
            _pad0: 0,
            p_linear_address: mapped.address_key,
            status: 0,
            flags: 0,
        };
        self.transport.rm_unmap_memory(&mut req)?;
        let st = NvStatus(req.status);
        if !st.is_ok() {
            return Err(LibRmError::RmStatus(st));
        }
        Ok(())
    }

    /// Maps physical `h_memory` into a GPU virtual address space (`h_dma`, `0x57`).
    #[allow(clippy::too_many_arguments)]
    pub fn map_memory_dma(
        &mut self,
        h_device: u32,
        h_dma: u32,
        h_memory: u32,
        offset: u64,
        length: u64,
        flags: u32,
        dma_offset: u64,
    ) -> Result<u64, LibRmError> {
        let h_client = self.require_client()?;
        let mut req = RmMapMemoryDma {
            h_client,
            h_device,
            h_dma,
            h_memory,
            offset,
            length,
            flags,
            dma_offset,
            ..Default::default()
        };
        self.transport.rm_map_memory_dma(&mut req)?;
        let st = NvStatus(req.status);
        if !st.is_ok() {
            return Err(LibRmError::RmStatus(st));
        }
        Ok(req.dma_offset)
    }

    /// Unmaps a GPU VA mapping created with [`RmSession::map_memory_dma`].
    pub fn unmap_memory_dma(
        &mut self,
        h_device: u32,
        h_dma: u32,
        h_memory: u32,
        dma_offset: u64,
        size: u64,
    ) -> Result<(), LibRmError> {
        let h_client = self.require_client()?;
        let mut req = RmUnmapMemoryDma {
            h_client,
            h_device,
            h_dma,
            h_memory,
            dma_offset,
            size,
            ..Default::default()
        };
        self.transport.rm_unmap_memory_dma(&mut req)?;
        let st = NvStatus(req.status);
        if !st.is_ok() {
            return Err(LibRmError::RmStatus(st));
        }
        Ok(())
    }

    pub fn dup_object(
        &mut self,
        h_parent: u32,
        h_client_src: u32,
        h_object_src: u32,
        flags: u32,
    ) -> Result<u32, LibRmError> {
        let h_client = self.require_client()?;
        let h_new = self.alloc_user_handle();
        let mut req = RmDupObject {
            h_client,
            h_parent,
            h_object: h_new,
            h_client_src,
            h_object_src,
            flags,
            status: 0,
        };
        self.transport.rm_dup_object(&mut req)?;
        let st = NvStatus(req.status);
        if !st.is_ok() {
            return Err(LibRmError::RmStatus(st));
        }
        Ok(req.h_object)
    }

    pub fn share_object(
        &mut self,
        h_object: u32,
        target: u32,
        access_mask: u32,
        share_type: u16,
        action: u8,
    ) -> Result<(), LibRmError> {
        let h_client = self.require_client()?;
        let mut req = RmShareObject {
            h_client,
            h_object,
            share_policy: nvd_uapi::RsSharePolicy {
                target,
                access_mask,
                share_type,
                action,
                _pad: 0,
            },
            status: 0,
        };
        self.transport.rm_share_object(&mut req)?;
        let st = NvStatus(req.status);
        if !st.is_ok() {
            return Err(LibRmError::RmStatus(st));
        }
        Ok(())
    }

    pub fn alloc_os_event(&mut self, h_device: u32) -> Result<u32, LibRmError> {
        let h_client = self.require_client()?;
        let mut req = AllocOsEvent {
            h_client,
            h_device,
            fd: 0,
            status: 0,
        };
        self.transport.alloc_os_event(&mut req)?;
        let st = NvStatus(req.status);
        if !st.is_ok() {
            return Err(LibRmError::RmStatus(st));
        }
        Ok(req.fd)
    }

    pub fn free_os_event(&mut self, h_device: u32, event_id: u32) -> Result<(), LibRmError> {
        let h_client = self.require_client()?;
        let mut req = FreeOsEvent {
            h_client,
            h_device,
            fd: event_id,
            status: 0,
        };
        self.transport.free_os_event(&mut req)?;
        let st = NvStatus(req.status);
        if !st.is_ok() {
            return Err(LibRmError::RmStatus(st));
        }
        Ok(())
    }

    pub fn get_event_data(&mut self, payload: &mut [u8]) -> Result<(usize, bool), LibRmError> {
        let mut req = RmGetEventData::default();
        let n = self.transport.rm_get_event_data(&mut req, payload)?;
        let st = NvStatus(req.status);
        if !st.is_ok() {
            return Err(LibRmError::RmStatus(st));
        }
        Ok((n, req.more_events != 0))
    }

    // ---- Typed subdevice telemetry queries ----

    pub fn query_gpu_name(&mut self, h_subdevice: u32) -> Result<String, LibRmError> {
        let mut buf = [0u8; CtrlGpuNameString::SIZE];
        self.rm_control(h_subdevice, CMD_GPU_GET_NAME_STRING, 0, &mut buf)?;
        let parsed = CtrlGpuNameString::from_bytes(&buf)?;
        Ok(parsed.as_str().to_string())
    }

    pub fn query_gpu_short_name(&mut self, h_subdevice: u32) -> Result<String, LibRmError> {
        let mut buf = [0u8; CtrlGpuShortNameString::SIZE];
        self.rm_control(h_subdevice, CMD_GPU_GET_SHORT_NAME_STRING, 0, &mut buf)?;
        let parsed = CtrlGpuShortNameString::from_bytes(&buf)?;
        Ok(parsed.as_str().to_string())
    }

    pub fn query_arch_info(&mut self, h_subdevice: u32) -> Result<CtrlMcArchInfo, LibRmError> {
        let mut buf = [0u8; CtrlMcArchInfo::SIZE];
        self.rm_control(h_subdevice, CMD_MC_GET_ARCH_INFO, 0, &mut buf)?;
        Ok(CtrlMcArchInfo::from_bytes(&buf)?)
    }

    pub fn query_pci_info(&mut self, h_subdevice: u32) -> Result<CtrlBusPciInfo, LibRmError> {
        let mut buf = [0u8; CtrlBusPciInfo::SIZE];
        self.rm_control(h_subdevice, CMD_BUS_GET_PCI_INFO, 0, &mut buf)?;
        Ok(CtrlBusPciInfo::from_bytes(&buf)?)
    }

    pub fn query_fb_info(&mut self, h_subdevice: u32) -> Result<FbSummary, LibRmError> {
        let req = CtrlFbGetInfoV2::with_indices(&[
            fb_info_index::RAM_SIZE,
            fb_info_index::HEAP_SIZE,
            fb_info_index::HEAP_FREE,
            fb_info_index::BAR1_SIZE,
            fb_info_index::BUS_WIDTH,
            fb_info_index::RAM_TYPE,
        ]);
        let mut buf = vec![0u8; CtrlFbGetInfoV2::SIZE];
        req.to_bytes(&mut buf)?;
        self.rm_control(h_subdevice, CMD_FB_GET_INFO_V2, 0, &mut buf)?;
        let resp = CtrlFbGetInfoV2::from_bytes(&buf)?;
        Ok(FbSummary {
            total_vram_kib: resp.find(fb_info_index::RAM_SIZE).unwrap_or(0),
            heap_vram_kib: resp.find(fb_info_index::HEAP_SIZE).unwrap_or(0),
            free_vram_kib: resp.find(fb_info_index::HEAP_FREE).unwrap_or(0),
            bar1_kib: resp.find(fb_info_index::BAR1_SIZE).unwrap_or(0),
            bus_width_bits: resp.find(fb_info_index::BUS_WIDTH).unwrap_or(0),
            ram_type: resp.find(fb_info_index::RAM_TYPE).unwrap_or(0),
        })
    }

    pub fn query_temperature_c(&mut self, h_subdevice: u32) -> Result<Option<u32>, LibRmError> {
        let mut buf = vec![0u8; thermal_exec_v2::SIZE];
        thermal_exec_v2::build_temp_query(&mut buf)?;
        match self.rm_control(h_subdevice, CMD_THERMAL_SYSTEM_EXECUTE_V2, 0, &mut buf) {
            Ok(()) => Ok(thermal_exec_v2::parse_temp_c(&buf)),
            Err(LibRmError::RmStatus(st))
                if st == NvStatus::NOT_SUPPORTED || st == NvStatus::INVALID_ARGUMENT =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    pub fn query_power_mw(&mut self, h_subdevice: u32) -> Result<(Option<u32>, Option<u32>), LibRmError> {
        let mut draw_buf = vec![0u8; power_ctrl::PWR_MONITOR_STATUS_SIZE];
        let draw_mw = match self.rm_control(h_subdevice, CMD_PMGR_PWR_MONITOR_GET_STATUS, 0, &mut draw_buf) {
            Ok(()) => power_ctrl::parse_total_gpu_mw(&draw_buf),
            Err(LibRmError::RmStatus(st))
                if st == NvStatus::NOT_SUPPORTED || st == NvStatus::INVALID_ARGUMENT =>
            {
                None
            }
            Err(e) => return Err(e),
        };

        let mut lim_buf = [0u8; power_ctrl::PWR_LIMIT_GET_SIZE];
        let limit_mw = match self.rm_control(
            h_subdevice,
            CMD_PMGR_PWR_POLICY_IDX_LIMIT_ARB_OUTPUT_GET,
            0,
            &mut lim_buf,
        ) {
            Ok(()) => power_ctrl::parse_limit_mw(&lim_buf),
            Err(LibRmError::RmStatus(st))
                if st == NvStatus::NOT_SUPPORTED || st == NvStatus::INVALID_ARGUMENT =>
            {
                None
            }
            Err(e) => return Err(e),
        };
        Ok((draw_mw, limit_mw))
    }

    pub fn query_clocks_khz(&mut self, h_subdevice: u32) -> Result<(Option<u32>, Option<u32>), LibRmError> {
        let mut buf = vec![0u8; clk_info_v2::SIZE];
        clk_info_v2::build_query(&mut buf, &[clk_info_v2::DOMAIN_GPC, clk_info_v2::DOMAIN_MCLK])?;
        match self.rm_control(h_subdevice, CMD_CLK_GET_INFO_V2, 0, &mut buf) {
            Ok(()) => Ok(clk_info_v2::parse_clocks_khz(&buf)),
            Err(LibRmError::RmStatus(st))
                if st == NvStatus::NOT_SUPPORTED || st == NvStatus::INVALID_ARGUMENT =>
            {
                Ok((None, None))
            }
            Err(e) => Err(e),
        }
    }

    pub fn query_utilization(&mut self, h_subdevice: u32) -> Result<(Option<u32>, Option<u32>), LibRmError> {
        let mut buf = vec![0u8; perf_util_v2::SIZE];
        match self.rm_control(h_subdevice, CMD_PERF_GET_UTILIZATION_V2, 0, &mut buf) {
            Ok(()) => Ok(perf_util_v2::parse_utilization_pct(&buf)),
            Err(LibRmError::RmStatus(st))
                if st == NvStatus::NOT_SUPPORTED || st == NvStatus::INVALID_ARGUMENT =>
            {
                Ok((None, None))
            }
            Err(e) => Err(e),
        }
    }

    /// Queries a complete telemetry snapshot for GPU `index` using its [`CardInfo`] and subdevice handle.
    pub fn query_telemetry_snapshot(
        &mut self,
        index: usize,
        card: &CardInfo,
        h_subdevice: u32,
    ) -> Result<GpuTelemetry, LibRmError> {
        let name = self.query_gpu_name(h_subdevice)?;
        let short_name = self.query_gpu_short_name(h_subdevice)?;
        let arch = self.query_arch_info(h_subdevice)?;
        let bus_pci = self.query_pci_info(h_subdevice)?;
        let fb = self.query_fb_info(h_subdevice)?;
        let temperature_c = self.query_temperature_c(h_subdevice)?;
        let (power_draw_mw, power_limit_mw) = self.query_power_mw(h_subdevice)?;
        let (gpc_clock_khz, mem_clock_khz) = self.query_clocks_khz(h_subdevice)?;
        let (gpu_util_pct, mem_util_pct) = self.query_utilization(h_subdevice)?;

        let vendor_id = if card.pci_info.vendor_id != 0 {
            card.pci_info.vendor_id
        } else {
            (bus_pci.pci_device_id & 0xffff) as u16
        };
        let device_id = if card.pci_info.device_id != 0 {
            card.pci_info.device_id
        } else {
            (bus_pci.pci_device_id >> 16) as u16
        };

        Ok(GpuTelemetry {
            index,
            name,
            short_name,
            arch_name: arch.arch_family_name().to_string(),
            architecture: arch.architecture,
            implementation: arch.implementation,
            domain: card.pci_info.domain,
            bus: card.pci_info.bus,
            slot: card.pci_info.slot,
            function: card.pci_info.function,
            vendor_id,
            device_id,
            fb,
            temperature_c,
            power_draw_mw,
            power_limit_mw,
            gpc_clock_khz,
            mem_clock_khz,
            gpu_util_pct,
            mem_util_pct,
        })
    }
}
