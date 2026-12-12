//! Clean-room `#![no_std]` ABI crate shared between macOS `NVDCore` (`NVDUserClient`)
//! and userspace RM clients (`librmapi`, `nvd-smi`, Metal/Vulkan UMDs).
//!
//! Wire layouts and sizes match [`core/nv-core-abi`](../../../../core/nv-core-abi/src/lib.rs),
//! [`core/nv-core/src/rmapi`](../../../../core/nv-core/src/rmapi/node.rs), and
//! [docs/RM-UAPI.md](../../../../docs/RM-UAPI.md).
#![no_std]

pub mod classes;
pub mod controls;
pub mod selectors;
pub mod status;
pub mod wire;

pub use classes::*;
pub use controls::*;
pub use selectors::*;
pub use status::NvStatus;
pub use wire::*;

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip<T: WireStruct + core::fmt::Debug + PartialEq>(v: T) {
        let mut buf = [0u8; 2048];
        let slice = &mut buf[..T::SIZE];
        v.to_bytes(slice).unwrap();
        let decoded = T::from_bytes(slice).unwrap();
        assert_eq!(decoded, v);
        assert!(T::from_bytes(&slice[..T::SIZE - 1]).is_err());
    }

    #[test]
    fn selectors_cover_0_through_14() {
        for idx in 0..NvdSelector::COUNT {
            let sel = NvdSelector::try_from(idx).unwrap();
            assert_eq!(sel.as_u32(), idx);
        }
        assert_eq!(NvdSelector::try_from(15), Err(15));
    }

    #[test]
    fn memory_cookie_encoding() {
        assert_eq!(
            NvdMemoryCookie::from_raw(NVD_MEM_TYPE_EVENT_QUEUE),
            Some(NvdMemoryCookie::EventQueue)
        );
        assert_eq!(
            NvdMemoryCookie::from_raw(1),
            Some(NvdMemoryCookie::MapSlot(1))
        );
        assert_eq!(
            NvdMemoryCookie::from_raw(NVD_MEM_COOKIE_MAX),
            Some(NvdMemoryCookie::MapSlot(NVD_MEM_COOKIE_MAX))
        );
        assert_eq!(NvdMemoryCookie::from_raw(0), None);
        assert_eq!(NvdMemoryCookie::from_raw(0x8000_0000), None);
    }

    #[test]
    fn wire_headers_roundtrip() {
        roundtrip(PciInfo {
            domain: 0,
            bus: 1,
            slot: 0,
            function: 0,
            _pad: 0,
            vendor_id: 0x10de,
            device_id: 0x1f08,
        });
        roundtrip(CardInfo {
            valid: 1,
            _pad0: [0; 3],
            pci_info: PciInfo {
                domain: 0,
                bus: 1,
                slot: 0,
                function: 0,
                _pad: 0,
                vendor_id: 0x10de,
                device_id: 0x1f08,
            },
            gpu_id: 0x100,
            interrupt_line: 16,
            _pad1: 0,
            reg_address: 0xde00_0000,
            reg_size: 0x100_0000,
            fb_address: 0xc000_0000,
            fb_size: 6u64 << 30,
            minor_number: 0,
            dev_name: *b"nvidia0\0\0\0",
            _pad2: [0; 2],
        });
        roundtrip(RmApiVersion::with_version(DRIVER_VERSION));
        roundtrip(RmAlloc {
            h_root: 0xc1d0_0001,
            h_parent: 0xc1d0_0001,
            h_new: 0xdead_0001,
            class: CLASS_DEVICE,
            params: 0x1000,
            rights: 0,
            params_size: 56,
            flags: 0,
            status: 0,
            _pad: 0,
        });
        roundtrip(RmAlloc21::default());
        roundtrip(RmAllocObject::default());
        roundtrip(RmFree {
            h_root: 1,
            h_parent: 1,
            h_object: 2,
            status: 0,
        });
        roundtrip(RmControl {
            h_client: 1,
            h_object: 3,
            cmd: CMD_MC_GET_ARCH_INFO,
            flags: 0,
            params: 0x2000,
            params_size: 16,
            status: 0,
        });
        roundtrip(RmMapMemory {
            h_client: 1,
            h_device: 2,
            h_memory: 4,
            _pad0: 0,
            offset: 0,
            length: 4096,
            p_linear_address: 0xdead_beef,
            status: 0,
            flags: 0,
            fd: -1,
            _pad1: 0,
        });
        roundtrip(RmUnmapMemory::default());
        roundtrip(RmMapMemoryDma::default());
        roundtrip(RmUnmapMemoryDma::default());
        roundtrip(RmDupObject::default());
        roundtrip(RmShareObject::default());
        roundtrip(AllocOsEvent::default());
        roundtrip(FreeOsEvent::default());
        roundtrip(RmGetEventData::default());
    }

    #[test]
    fn alloc_and_ctrl_params_roundtrip() {
        roundtrip(Nv0080AllocParams::default());
        roundtrip(Nv2080AllocParams { sub_device_id: 0 });
        roundtrip(NvVaspaceAllocParams::default());
        roundtrip(NvMemoryAllocParams::default());
        roundtrip(NvChannelGroupAllocParams::default());
        roundtrip(NvChannelAllocParams::default());
        roundtrip(NvEventOsEventParams::default());
        roundtrip(CtrlGpuNameString::default());
        roundtrip(CtrlGpuShortNameString::default());
        roundtrip(CtrlMcArchInfo::default());
        roundtrip(CtrlBusPciInfo::default());
        roundtrip(CtrlFbGetInfoV2::with_indices(&[fb_info_index::RAM_SIZE]));
    }
}
