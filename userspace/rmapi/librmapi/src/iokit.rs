//! macOS IOKit transport communicating with `NVDCore` (`NVDUserClient`) via
//! `IOServiceMatching("NVDCore")`, `IOServiceOpen`, `IOConnectCallMethod`,
//! `IOConnectCallStructMethod`, and `IOConnectMapMemory64`.
//!
//! Hardware safety: [`IokitTransport::open`] is never called by automated unit tests so that
//! real GPU PCI / IOKit services are untouched during verification (`AGENTS.md` §2).

use crate::error::LibRmError;
use crate::transport::{MapMemoryResult, QueueSurfaceImport, RmTransport};
use core::ffi::{c_char, c_void};
use nvd_uapi::{
    AllocOsEvent, CardInfo, FreeOsEvent, NvdSelector, RmAlloc, RmApiVersion, RmControl,
    RmDupObject, RmFree, RmGetEventData, RmMapMemory, RmMapMemoryDma, RmMapMemoryScalars,
    RmShareObject, RmUnmapMemory, RmUnmapMemoryDma, WireStruct, IOKIT_MAX_INLINE_STRUCT,
};
use nvd_uapi::selectors::{NVD_QUEUE_IMPORT_IOSURFACE, NVD_QUEUE_RM_BASE, NVD_QUEUE_RM_COUNT};

#[allow(non_camel_case_types)]
type io_object_t = u32;
#[allow(non_camel_case_types)]
type io_service_t = io_object_t;
#[allow(non_camel_case_types)]
type io_connect_t = io_object_t;
#[allow(non_camel_case_types)]
type kern_return_t = i32;
#[allow(non_camel_case_types)]
type mach_port_t = u32;
#[allow(non_camel_case_types)]
type task_port_t = mach_port_t;
#[allow(non_camel_case_types)]
type mach_vm_address_t = u64;
#[allow(non_camel_case_types)]
type mach_vm_size_t = u64;
#[allow(non_camel_case_types)]
type IOOptionBits = u32;
#[allow(non_camel_case_types)]
type CFMutableDictionaryRef = *mut c_void;
#[allow(non_camel_case_types)]
type CFDictionaryRef = *const c_void;

const KERN_SUCCESS: kern_return_t = 0;
const K_IO_MAIN_PORT_DEFAULT: mach_port_t = 0;
const K_IO_MAP_ANYWHERE: IOOptionBits = 0x0000_0001;
const SERVICE_NAME: &core::ffi::CStr = c"NVDCore";
const MAX_CARDS: usize = 32;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {}

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    static mach_task_self_: mach_port_t;

    fn IOServiceMatching(name: *const c_char) -> CFMutableDictionaryRef;
    fn IOServiceGetMatchingService(
        main_port: mach_port_t,
        matching: CFDictionaryRef,
    ) -> io_service_t;
    fn IOServiceOpen(
        service: io_service_t,
        owning_task: task_port_t,
        r#type: u32,
        connect: *mut io_connect_t,
    ) -> kern_return_t;
    fn IOServiceClose(connect: io_connect_t) -> kern_return_t;
    fn IOObjectRelease(object: io_object_t) -> kern_return_t;
    fn IOObjectConformsTo(object: io_object_t, class_name: *const c_char) -> i32;
    fn IOConnectAddClient(connect: io_connect_t, client: io_connect_t) -> kern_return_t;

    fn IOConnectCallMethod(
        connection: mach_port_t,
        selector: u32,
        input: *const u64,
        input_cnt: u32,
        input_struct: *const c_void,
        input_struct_cnt: usize,
        output: *mut u64,
        output_cnt: *mut u32,
        output_struct: *mut c_void,
        output_struct_cnt: *mut usize,
    ) -> kern_return_t;

    // macOS SDK IOKit/IOKitLib.h.
    fn IOConnectCallScalarMethod(
        connection: mach_port_t,
        selector: u32,
        input: *const u64,
        input_cnt: u32,
        output: *mut u64,
        output_cnt: *mut u32,
    ) -> kern_return_t;

    fn IOConnectCallStructMethod(
        connection: mach_port_t,
        selector: u32,
        input_struct: *const c_void,
        input_struct_cnt: usize,
        output_struct: *mut c_void,
        output_struct_cnt: *mut usize,
    ) -> kern_return_t;

    fn IOConnectMapMemory64(
        connect: io_connect_t,
        memory_type: u32,
        into_task: task_port_t,
        at_address: *mut mach_vm_address_t,
        of_size: *mut mach_vm_size_t,
        options: IOOptionBits,
    ) -> kern_return_t;

    fn IOConnectUnmapMemory64(
        connect: io_connect_t,
        memory_type: u32,
        from_task: task_port_t,
        at_address: mach_vm_address_t,
    ) -> kern_return_t;
}

#[inline]
unsafe fn current_task() -> task_port_t {
    mach_task_self_
}

#[derive(Clone, Copy, Debug)]
struct ActiveMapping {
    address_key: u64,
    map_cookie: u32,
    virtual_address: u64,
}

/// Live macOS `IOUserClient` connection to `NVDCore` (`NVDUserClient`).
pub struct IokitTransport {
    connect: io_connect_t,
    shared: io_connect_t,
    selector_base: u32,
    mappings: Vec<ActiveMapping>,
}

impl IokitTransport {
    /// Matches `"NVDCore"` in the IOKit registry and opens an `NVDUserClient` connection.
    ///
    /// Returns [`LibRmError::DriverNotLoaded`] if no `NVDCore` service is present.
    pub fn open() -> Result<Self, LibRmError> {
        // SAFETY: `IOServiceMatching` accepts a static NUL-terminated C string and returns a
        // retained matching dictionary that `IOServiceGetMatchingService` consumes one reference
        // of (including on NULL return). `IOServiceOpen` opens user client type 0 against
        // `mach_task_self_`, and `IOObjectRelease` balances `service`.
        unsafe {
            let matching = IOServiceMatching(SERVICE_NAME.as_ptr());
            if matching.is_null() {
                return Err(LibRmError::IokitError {
                    operation: "IOServiceMatching",
                    kern_return: -1,
                });
            }
            let service = IOServiceGetMatchingService(K_IO_MAIN_PORT_DEFAULT, matching);
            if service == 0 {
                return Err(LibRmError::DriverNotLoaded);
            }
            let mut connect: io_connect_t = 0;
            let kr = IOServiceOpen(service, current_task(), 0, &mut connect);
            IOObjectRelease(service);
            if kr != KERN_SUCCESS {
                return Err(LibRmError::IokitError {
                    operation: "IOServiceOpen",
                    kern_return: kr,
                });
            }
            Ok(Self {
                connect,
                shared: 0,
                selector_base: 0,
                mappings: Vec::new(),
            })
        }
    }

    /// Opens a queue and links the same task's shared client on NVDAccel2.
    pub fn open_accelerator(service: u32) -> Result<Self, LibRmError> {
        let mut transport = Self {
            connect: 0,
            shared: 0,
            selector_base: NVD_QUEUE_RM_BASE,
            mappings: Vec::new(),
        };
        // SAFETY: IOKit validates the supplied service name and port. This
        // transport owns both opened connections, including on partial failure.
        unsafe {
            if service == 0 || IOObjectConformsTo(service, c"NVDAccel2".as_ptr()) == 0 {
                return Err(LibRmError::InvalidArgument("expected an NVDAccel2 service"));
            }
            for (kind, connection) in [(6, &mut transport.shared), (8, &mut transport.connect)] {
                let kr = IOServiceOpen(service, current_task(), kind, connection);
                if kr != KERN_SUCCESS {
                    return Err(LibRmError::IokitError { operation: "IOServiceOpen(NVDAccel2)", kern_return: kr });
                }
            }
            let kr = IOConnectAddClient(transport.connect, transport.shared);
            if kr != KERN_SUCCESS {
                return Err(LibRmError::IokitError { operation: "IOConnectAddClient(NVDAccel2)", kern_return: kr });
            }
        }
        Ok(transport)
    }

    fn selector(&self, selector: NvdSelector) -> Result<u32, LibRmError> {
        // NVDQueueBridge.hpp forwards only selectors 0..=8. Translating
        // RmDupObject unconditionally would invoke the unrelated import method.
        if self.selector_base == NVD_QUEUE_RM_BASE && selector.as_u32() >= NVD_QUEUE_RM_COUNT {
            return Err(LibRmError::Unsupported("RM selector unavailable on NVDAccel2"));
        }
        Ok(self.selector_base + selector.as_u32())
    }

    pub fn connect_port(&self) -> u32 {
        self.connect
    }

    fn call_struct_inout<T: WireStruct>(
        &self,
        sel: NvdSelector,
        val: &mut T,
        op_name: &'static str,
    ) -> Result<(), LibRmError> {
        let mut in_buf = vec![0u8; T::SIZE];
        let mut out_buf = vec![0u8; T::SIZE];
        val.to_bytes(&mut in_buf)?;
        let mut out_len = out_buf.len();
        // SAFETY: `self.connect` is a valid `io_connect_t` opened in `Self::open`; `in_buf`
        // and `out_buf` have exact length `T::SIZE` initialized on the stack/heap.
        let kr = unsafe {
            IOConnectCallStructMethod(
                self.connect,
                self.selector(sel)?,
                in_buf.as_ptr().cast::<c_void>(),
                in_buf.len(),
                out_buf.as_mut_ptr().cast::<c_void>(),
                &mut out_len,
            )
        };
        if kr != KERN_SUCCESS {
            return Err(LibRmError::IokitError {
                operation: op_name,
                kern_return: kr,
            });
        }
        if out_len != T::SIZE {
            return Err(LibRmError::ProtocolError(
                "IOConnectCallStructMethod returned unexpected struct size",
            ));
        }
        *val = T::from_bytes(&out_buf)?;
        Ok(())
    }
}

impl Drop for IokitTransport {
    fn drop(&mut self) {
        // SAFETY: Best-effort teardown of active `IOConnectMapMemory64` mappings and `connect`.
        unsafe {
            let task = current_task();
            for m in self.mappings.drain(..) {
                let _ = IOConnectUnmapMemory64(self.connect, m.map_cookie, task, m.virtual_address);
            }
            if self.connect != 0 {
                let _ = IOServiceClose(self.connect);
                self.connect = 0;
            }
            if self.shared != 0 {
                let _ = IOServiceClose(self.shared);
            }
        }
    }
}

impl RmTransport for IokitTransport {
    fn mode_name(&self) -> &'static str {
        "iokit"
    }

    fn card_info(&mut self) -> Result<Vec<CardInfo>, LibRmError> {
        let mut out_buf = vec![0u8; MAX_CARDS * CardInfo::SIZE];
        let mut out_len = out_buf.len();
        let mut scalar_out_cnt: u32 = 0;
        // SAFETY: `self.connect` is valid; `out_buf` provides capacity for up to 32 `CardInfo` records.
        let kr = unsafe {
            IOConnectCallMethod(
                self.connect,
                self.selector(NvdSelector::OpenClient)?,
                core::ptr::null(),
                0,
                core::ptr::null(),
                0,
                core::ptr::null_mut(),
                &mut scalar_out_cnt,
                out_buf.as_mut_ptr().cast::<c_void>(),
                &mut out_len,
            )
        };
        if kr != KERN_SUCCESS {
            return Err(LibRmError::IokitError {
                operation: "OpenClient(CardInfo)",
                kern_return: kr,
            });
        }
        if out_len % CardInfo::SIZE != 0 {
            return Err(LibRmError::ProtocolError(
                "CardInfo output size is not a multiple of 72 bytes",
            ));
        }
        let count = out_len / CardInfo::SIZE;
        let mut cards = Vec::with_capacity(count);
        for chunk in out_buf[..out_len].chunks_exact(CardInfo::SIZE) {
            let card = CardInfo::from_bytes(chunk)?;
            if card.valid != 0 {
                cards.push(card);
            }
        }
        Ok(cards)
    }

    fn negotiate_version(&mut self, req: &mut RmApiVersion) -> Result<(), LibRmError> {
        self.call_struct_inout(NvdSelector::NegotiateVersion, req, "NegotiateVersion")
    }

    fn rm_alloc(&mut self, req: &mut RmAlloc, params: &mut [u8]) -> Result<(), LibRmError> {
        let params_len = params.len();
        req.params_size = params_len as u32;
        req.params = if params_len == 0 {
            0
        } else {
            params.as_mut_ptr() as u64
        };

        let inline_total = RmAlloc::SIZE + params_len;
        let scalar_in: [u64; 1] = [0]; // nestedRightsLen = 0
        let mut scalar_out_cnt: u32 = 0;

        if inline_total <= IOKIT_MAX_INLINE_STRUCT {
            let mut in_buf = vec![0u8; inline_total];
            let mut out_buf = vec![0u8; inline_total];
            req.to_bytes(&mut in_buf[..RmAlloc::SIZE])?;
            if params_len > 0 {
                in_buf[RmAlloc::SIZE..].copy_from_slice(params);
            }
            let mut out_len = out_buf.len();
            // SAFETY: Inline struct packs `RmAlloc(48) || params` within XNU's 4 KiB cap.
            let kr = unsafe {
                IOConnectCallMethod(
                    self.connect,
                    self.selector(NvdSelector::RmAlloc)?,
                    scalar_in.as_ptr(),
                    scalar_in.len() as u32,
                    in_buf.as_ptr().cast::<c_void>(),
                    in_buf.len(),
                    core::ptr::null_mut(),
                    &mut scalar_out_cnt,
                    out_buf.as_mut_ptr().cast::<c_void>(),
                    &mut out_len,
                )
            };
            if kr != KERN_SUCCESS {
                return Err(LibRmError::IokitError {
                    operation: "RmAlloc",
                    kern_return: kr,
                });
            }
            if out_len < RmAlloc::SIZE {
                return Err(LibRmError::ProtocolError("RmAlloc returned short struct"));
            }
            *req = RmAlloc::from_bytes(&out_buf[..RmAlloc::SIZE])?;
            if params_len > 0 && out_len >= RmAlloc::SIZE + params_len {
                params.copy_from_slice(&out_buf[RmAlloc::SIZE..RmAlloc::SIZE + params_len]);
            }
            Ok(())
        } else {
            // > 4 KiB OOL path: kernel reads/writes `params` via IOMemoryDescriptor::withAddressRange.
            let mut in_buf = [0u8; RmAlloc::SIZE];
            let mut out_buf = [0u8; RmAlloc::SIZE];
            req.to_bytes(&mut in_buf)?;
            let mut out_len = out_buf.len();
            // SAFETY: Fixed 48 B header passes `req.params` user VA for OOL kernel mapping.
            let kr = unsafe {
                IOConnectCallMethod(
                    self.connect,
                    self.selector(NvdSelector::RmAlloc)?,
                    scalar_in.as_ptr(),
                    scalar_in.len() as u32,
                    in_buf.as_ptr().cast::<c_void>(),
                    in_buf.len(),
                    core::ptr::null_mut(),
                    &mut scalar_out_cnt,
                    out_buf.as_mut_ptr().cast::<c_void>(),
                    &mut out_len,
                )
            };
            if kr != KERN_SUCCESS {
                return Err(LibRmError::IokitError {
                    operation: "RmAlloc(OOL)",
                    kern_return: kr,
                });
            }
            if out_len != RmAlloc::SIZE {
                return Err(LibRmError::ProtocolError("RmAlloc(OOL) returned wrong size"));
            }
            *req = RmAlloc::from_bytes(&out_buf)?;
            Ok(())
        }
    }

    fn rm_free(&mut self, req: &mut RmFree) -> Result<(), LibRmError> {
        self.call_struct_inout(NvdSelector::RmFree, req, "RmFree")
    }

    fn rm_control(&mut self, req: &mut RmControl, params: &mut [u8]) -> Result<(), LibRmError> {
        let params_len = params.len();
        req.params_size = params_len as u32;
        req.params = if params_len == 0 {
            0
        } else {
            params.as_mut_ptr() as u64
        };

        let scalar_in: [u64; 2] = [params_len as u64, 0];
        let mut scalar_out_cnt: u32 = 0;
        let inline_total = RmControl::SIZE + params_len;

        if inline_total <= IOKIT_MAX_INLINE_STRUCT {
            let mut in_buf = vec![0u8; inline_total];
            let mut out_buf = vec![0u8; inline_total];
            req.to_bytes(&mut in_buf[..RmControl::SIZE])?;
            if params_len > 0 {
                in_buf[RmControl::SIZE..].copy_from_slice(params);
            }
            let mut out_len = out_buf.len();
            // SAFETY: Inline struct packs `RmControl(32) || params` within XNU's 4 KiB cap.
            let kr = unsafe {
                IOConnectCallMethod(
                    self.connect,
                    self.selector(NvdSelector::RmControl)?,
                    scalar_in.as_ptr(),
                    scalar_in.len() as u32,
                    in_buf.as_ptr().cast::<c_void>(),
                    in_buf.len(),
                    core::ptr::null_mut(),
                    &mut scalar_out_cnt,
                    out_buf.as_mut_ptr().cast::<c_void>(),
                    &mut out_len,
                )
            };
            if kr != KERN_SUCCESS {
                return Err(LibRmError::IokitError {
                    operation: "RmControl",
                    kern_return: kr,
                });
            }
            if out_len < RmControl::SIZE {
                return Err(LibRmError::ProtocolError("RmControl returned short struct"));
            }
            *req = RmControl::from_bytes(&out_buf[..RmControl::SIZE])?;
            if params_len > 0 && out_len >= RmControl::SIZE + params_len {
                params.copy_from_slice(&out_buf[RmControl::SIZE..RmControl::SIZE + params_len]);
            }
            Ok(())
        } else {
            // > 4 KiB OOL path (e.g. `0x2080_a613` PMGR power status at 16,916 B).
            let mut in_buf = [0u8; RmControl::SIZE];
            let mut out_buf = [0u8; RmControl::SIZE];
            req.to_bytes(&mut in_buf)?;
            let mut out_len = out_buf.len();
            // SAFETY: Fixed 32 B header passes user pointer in `req.params` (`params_len` > 4 KiB).
            let kr = unsafe {
                IOConnectCallMethod(
                    self.connect,
                    self.selector(NvdSelector::RmControl)?,
                    scalar_in.as_ptr(),
                    scalar_in.len() as u32,
                    in_buf.as_ptr().cast::<c_void>(),
                    in_buf.len(),
                    core::ptr::null_mut(),
                    &mut scalar_out_cnt,
                    out_buf.as_mut_ptr().cast::<c_void>(),
                    &mut out_len,
                )
            };
            if kr != KERN_SUCCESS {
                return Err(LibRmError::IokitError {
                    operation: "RmControl(OOL)",
                    kern_return: kr,
                });
            }
            if out_len != RmControl::SIZE {
                return Err(LibRmError::ProtocolError(
                    "RmControl(OOL) returned unexpected size",
                ));
            }
            *req = RmControl::from_bytes(&out_buf)?;
            Ok(())
        }
    }

    fn rm_map_memory(&mut self, req: &mut RmMapMemory) -> Result<MapMemoryResult, LibRmError> {
        let mut in_buf = [0u8; RmMapMemory::SIZE];
        let mut out_buf = [0u8; RmMapMemory::SIZE];
        req.to_bytes(&mut in_buf)?;
        let mut scalar_out = [0u64; 4];
        let mut scalar_out_cnt: u32 = 4;
        let mut out_len = out_buf.len();

        // SAFETY: `self.connect` is valid; buffers match `RmMapMemory::SIZE` and 4 scalar outputs.
        let kr = unsafe {
            IOConnectCallMethod(
                self.connect,
                self.selector(NvdSelector::RmMapMemory)?,
                core::ptr::null(),
                0,
                in_buf.as_ptr().cast::<c_void>(),
                in_buf.len(),
                scalar_out.as_mut_ptr(),
                &mut scalar_out_cnt,
                out_buf.as_mut_ptr().cast::<c_void>(),
                &mut out_len,
            )
        };
        if kr != KERN_SUCCESS {
            return Err(LibRmError::IokitError {
                operation: "RmMapMemory",
                kern_return: kr,
            });
        }
        if out_len != RmMapMemory::SIZE || scalar_out_cnt != 4 {
            return Err(LibRmError::ProtocolError(
                "RmMapMemory returned unexpected struct/scalar counts",
            ));
        }
        *req = RmMapMemory::from_bytes(&out_buf)?;
        let scalars = RmMapMemoryScalars::from_array(scalar_out);
        if req.status != 0 {
            return Ok(MapMemoryResult {
                scalars,
                virtual_address: 0,
                mapped_size: 0,
            });
        }

        let cookie = u32::try_from(scalars.map_cookie)
            .map_err(|_| LibRmError::ProtocolError("map_cookie out of u32 range"))?;
        let mut va: mach_vm_address_t = 0;
        let mut mapped_len: mach_vm_size_t = 0;
        // SAFETY: `cookie` was armed by selector 5; `IOConnectMapMemory64` maps it into `mach_task_self_`.
        let map_kr = unsafe {
            IOConnectMapMemory64(
                self.connect,
                cookie,
                current_task(),
                &mut va,
                &mut mapped_len,
                K_IO_MAP_ANYWHERE,
            )
        };
        if map_kr != KERN_SUCCESS {
            return Err(LibRmError::IokitError {
                operation: "IOConnectMapMemory64",
                kern_return: map_kr,
            });
        }
        req.p_linear_address = scalars.out_address_key;
        self.mappings.push(ActiveMapping {
            address_key: scalars.out_address_key,
            map_cookie: cookie,
            virtual_address: va,
        });
        Ok(MapMemoryResult {
            scalars,
            virtual_address: va,
            mapped_size: mapped_len,
        })
    }

    fn rm_unmap_memory(&mut self, req: &mut RmUnmapMemory) -> Result<(), LibRmError> {
        if let Some(pos) = self
            .mappings
            .iter()
            .position(|m| m.address_key == req.p_linear_address || m.virtual_address == req.p_linear_address)
        {
            let m = self.mappings.swap_remove(pos);
            // SAFETY: Unmap task VM mapping created by `IOConnectMapMemory64` before freeing slot.
            let unmap_kr = unsafe {
                IOConnectUnmapMemory64(self.connect, m.map_cookie, current_task(), m.virtual_address)
            };
            if unmap_kr != KERN_SUCCESS {
                return Err(LibRmError::IokitError {
                    operation: "IOConnectUnmapMemory64",
                    kern_return: unmap_kr,
                });
            }
            req.p_linear_address = m.address_key;
        }
        self.call_struct_inout(NvdSelector::RmUnmapMemory, req, "RmUnmapMemory")
    }

    fn rm_map_memory_dma(&mut self, req: &mut RmMapMemoryDma) -> Result<(), LibRmError> {
        self.call_struct_inout(NvdSelector::RmMapMemoryDma, req, "RmMapMemoryDma")
    }

    fn rm_unmap_memory_dma(&mut self, req: &mut RmUnmapMemoryDma) -> Result<(), LibRmError> {
        self.call_struct_inout(NvdSelector::RmUnmapMemoryDma, req, "RmUnmapMemoryDma")
    }

    fn import_iosurface(&mut self, req: QueueSurfaceImport) -> Result<(), LibRmError> {
        if self.selector_base != NVD_QUEUE_RM_BASE {
            return Err(LibRmError::Unsupported("IOSurface import requires NVDAccel2"));
        }
        let input = req.scalars();
        let mut output_count = 0;
        // SAFETY: The queue owns the connection. All six validated scalars
        // live through this synchronous call, which requests no outputs.
        let kr = unsafe {
            IOConnectCallScalarMethod(
                self.connect,
                NVD_QUEUE_IMPORT_IOSURFACE,
                input.as_ptr(),
                input.len() as u32,
                core::ptr::null_mut(),
                &mut output_count,
            )
        };
        if kr != KERN_SUCCESS {
            return Err(LibRmError::IokitError {
                operation: "ImportIOSurface",
                kern_return: kr,
            });
        }
        Ok(())
    }

    fn rm_dup_object(&mut self, req: &mut RmDupObject) -> Result<(), LibRmError> {
        self.call_struct_inout(NvdSelector::RmDupObject, req, "RmDupObject")
    }

    fn rm_share_object(&mut self, req: &mut RmShareObject) -> Result<(), LibRmError> {
        self.call_struct_inout(NvdSelector::RmShareObject, req, "RmShareObject")
    }

    fn alloc_os_event(&mut self, req: &mut AllocOsEvent) -> Result<(), LibRmError> {
        self.call_struct_inout(NvdSelector::AllocOsEvent, req, "AllocOsEvent")
    }

    fn free_os_event(&mut self, req: &mut FreeOsEvent) -> Result<(), LibRmError> {
        self.call_struct_inout(NvdSelector::FreeOsEvent, req, "FreeOsEvent")
    }

    fn rm_get_event_data(
        &mut self,
        req: &mut RmGetEventData,
        payload: &mut [u8],
    ) -> Result<usize, LibRmError> {
        req.p_event = if payload.is_empty() {
            0
        } else {
            payload.as_mut_ptr() as u64
        };
        let mut in_buf = [0u8; RmGetEventData::SIZE];
        let mut out_buf = vec![0u8; RmGetEventData::SIZE + payload.len().min(IOKIT_MAX_INLINE_STRUCT - RmGetEventData::SIZE)];
        req.to_bytes(&mut in_buf)?;
        let mut out_len = out_buf.len();
        // SAFETY: `self.connect` is valid; header is 16 B, optional trailing payload buffer.
        let kr = unsafe {
            IOConnectCallStructMethod(
                self.connect,
                self.selector(NvdSelector::RmGetEventData)?,
                in_buf.as_ptr().cast::<c_void>(),
                in_buf.len(),
                out_buf.as_mut_ptr().cast::<c_void>(),
                &mut out_len,
            )
        };
        if kr != KERN_SUCCESS {
            return Err(LibRmError::IokitError {
                operation: "RmGetEventData",
                kern_return: kr,
            });
        }
        if out_len < RmGetEventData::SIZE {
            return Err(LibRmError::ProtocolError("RmGetEventData short reply"));
        }
        *req = RmGetEventData::from_bytes(&out_buf[..RmGetEventData::SIZE])?;
        let extra = (out_len - RmGetEventData::SIZE).min(payload.len());
        if extra > 0 {
            payload[..extra].copy_from_slice(&out_buf[RmGetEventData::SIZE..RmGetEventData::SIZE + extra]);
        }
        Ok(extra)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_queue_import_does_not_alias_core_or_rm_dup() {
        // No service lookup or connection. Exercise only pre-dispatch guards.
        let mut transport = IokitTransport {
            connect: 0,
            shared: 0,
            selector_base: 0,
            mappings: Vec::new(),
        };
        let req = QueueSurfaceImport::new(1, 2, 3, 4, 4096, 0x1000).unwrap();
        assert!(matches!(transport.import_iosurface(req), Err(LibRmError::Unsupported(_))));
        for index in 0..NvdSelector::COUNT {
            assert_eq!(transport.selector(NvdSelector::try_from(index).unwrap()), Ok(index));
        }
        transport.selector_base = NVD_QUEUE_RM_BASE;
        assert_eq!(NVD_QUEUE_IMPORT_IOSURFACE, 0x109);
        for index in 0..NvdSelector::COUNT {
            let result = transport.selector(NvdSelector::try_from(index).unwrap());
            if index <= 8 {
                assert_eq!(result, Ok(0x100 + index));
            } else {
                assert!(matches!(result, Err(LibRmError::Unsupported(_))));
            }
        }
        assert!(matches!(
            transport.rm_dup_object(&mut RmDupObject::default()),
            Err(LibRmError::Unsupported(_))
        ));
    }
}
