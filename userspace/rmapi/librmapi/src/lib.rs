//! Clean-room userspace RM API library for macOS (`NVDCore` `IOUserClient`) and offline mocks.

pub mod error;
#[cfg(target_os = "macos")]
pub mod iokit;
pub mod mock;
pub mod session;
pub mod transport;

#[cfg(feature = "cabi")]
pub mod cabi;

pub use error::LibRmError;
#[cfg(target_os = "macos")]
pub use iokit::IokitTransport;
pub use mock::{MockGpuConfig, MockTransport};
pub use session::{FbSummary, GpuTelemetry, MappedMemory, RmSession};
pub use transport::{MapMemoryResult, RmTransport};
pub use nvd_uapi;

#[cfg(test)]
mod tests {
    use super::*;
    use nvd_uapi::{
        NvChannelAllocParams, NvChannelGroupAllocParams, NvStatus, NvVaspaceAllocParams,
        DRIVER_VERSION, NV_RM_API_VERSION_REPLY_RECOGNIZED,
    };

    #[test]
    fn mock_session_hierarchy_and_telemetry() {
        let mut rm = RmSession::connect_mock();
        assert_eq!(rm.mode_name(), "mock");

        let cards = rm.card_info().unwrap();
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].pci_info.vendor_id, 0x10de);
        assert_eq!(cards[0].pci_info.device_id, 0x1f08);
        assert_eq!(cards[0].fb_size, 6u64 << 30);

        let ver = rm.negotiate_default_version().unwrap();
        assert_eq!(ver.reply, NV_RM_API_VERSION_REPLY_RECOGNIZED);
        assert_eq!(ver.version_str().as_bytes(), DRIVER_VERSION);

        let h_client = rm.alloc_root().unwrap();
        let h_dev = rm.alloc_device(0).unwrap();
        let h_sub = rm.alloc_subdevice(h_dev, 0).unwrap();

        let snap = rm.query_telemetry_snapshot(0, &cards[0], h_sub).unwrap();
        assert_eq!(snap.name, "NVIDIA GeForce RTX 2060");
        assert_eq!(snap.short_name, "TU106");
        assert_eq!(snap.arch_name, "Turing");
        assert_eq!(snap.vendor_id, 0x10de);
        assert_eq!(snap.device_id, 0x1f08);
        assert_eq!(snap.fb.total_mib(), 6144);
        assert_eq!(snap.fb.bus_width_bits, 192);
        assert_eq!(snap.temperature_c, Some(42));
        assert_eq!(snap.power_draw_mw, Some(18_500));
        assert_eq!(snap.power_limit_mw, Some(160_000));
        assert_eq!(snap.gpc_clock_khz, Some(1_365_000));
        assert_eq!(snap.mem_clock_khz, Some(7_000_000));
        assert_eq!(snap.gpu_util_pct, Some(3));
        assert_eq!(snap.mem_util_pct, Some(5));
        // 0x2080_a613 (16,916 B) exceeds IOKIT_MAX_INLINE_STRUCT (4096 B).
        assert_eq!(rm.transport().ool_control_count, 1);

        rm.rm_free(h_dev, h_sub).unwrap();
        rm.rm_free(h_client, h_dev).unwrap();
        rm.rm_free(0, h_client).unwrap();
        assert_eq!(rm.client_handle(), None);
    }

    #[test]
    fn mock_memory_cpu_and_dma_map_lifecycle() {
        let mut rm = RmSession::connect_mock();
        let h_client = rm.alloc_root().unwrap();
        let h_dev = rm.alloc_device(0).unwrap();
        let h_sub = rm.alloc_subdevice(h_dev, 0).unwrap();

        let fb_before = rm.query_fb_info(h_sub).unwrap();
        let vram_size = 16 * 1024 * 1024u64;
        let (h_vram, _) = rm.alloc_vram(h_dev, vram_size).unwrap();
        let fb_after = rm.query_fb_info(h_sub).unwrap();
        assert_eq!(
            fb_before.free_vram_kib - fb_after.free_vram_kib,
            (vram_size / 1024) as u32
        );

        let (h_sys, _) = rm.alloc_sysmem(h_dev, 8192).unwrap();
        let mapped = rm.map_memory(h_dev, h_sys, 0, 8192, 0).unwrap();
        assert_ne!(mapped.virtual_address, 0);
        assert_eq!(mapped.length, 8192);
        // SAFETY: `MockTransport` backed `mapped.virtual_address` with an 8192-byte heap slice.
        unsafe {
            let ptr = mapped.virtual_address as *mut u32;
            ptr.write_volatile(0x1337_cafe);
            assert_eq!(ptr.read_volatile(), 0x1337_cafe);
        }
        rm.unmap_memory(mapped).unwrap();

        let h_va = rm
            .alloc_vaspace(
                h_dev,
                &NvVaspaceAllocParams {
                    va_size: 1u64 << 32,
                    big_page_size: 0x1_0000,
                    ..Default::default()
                },
            )
            .unwrap();
        let (h_virt, _) = rm.alloc_virtual_memory(h_dev, h_va, 2 * 1024 * 1024).unwrap();
        let gpu_va = rm
            .map_memory_dma(h_dev, h_virt, h_vram, 0, vram_size.min(2 * 1024 * 1024), 0, 0)
            .unwrap();
        assert_ne!(gpu_va, 0);
        rm.unmap_memory_dma(h_dev, h_virt, h_vram, gpu_va, 2 * 1024 * 1024)
            .unwrap();

        let h_tsg = rm
            .alloc_channel_group(h_dev, &NvChannelGroupAllocParams::default())
            .unwrap();
        let mut invalid = NvChannelAllocParams {
            h_va_space: h_va,
            gp_fifo_entries: 1024,
            ..Default::default()
        };
        assert!(matches!(rm.alloc_channel(h_tsg, None, &mut invalid),
            Err(LibRmError::RmStatus(status)) if status == NvStatus::INVALID_ARGUMENT));
        let mut ch_params = NvChannelAllocParams {
            gp_fifo_entries: 1024,
            ..Default::default()
        };
        let _h_ch = rm.alloc_channel(h_tsg, None, &mut ch_params).unwrap();
        assert!(ch_params.cid >= 1);

        rm.rm_free(h_dev, h_vram).unwrap();
        let fb_freed = rm.query_fb_info(h_sub).unwrap();
        assert_eq!(fb_freed.free_vram_kib, fb_before.free_vram_kib);
        rm.rm_free(0, h_client).unwrap();
    }

    #[test]
    fn mock_channel_schedule_and_submit_token_controls() {
        let mut rm = RmSession::connect_mock();
        rm.alloc_root().unwrap();
        let device = rm.alloc_device(0).unwrap();
        let group = rm.alloc_channel_group(device, &NvChannelGroupAllocParams::default()).unwrap();
        let mut params = NvChannelAllocParams { gp_fifo_entries: 1024, ..Default::default() };
        let channel = rm.alloc_channel(group, None, &mut params).unwrap();
        let schedule = nvd_uapi::CMD_TSG_GPFIFO_SCHEDULE;
        let token = nvd_uapi::CMD_GPFIFO_GET_WORK_SUBMIT_TOKEN;
        assert_eq!(rm.rm_control(group, schedule, 0, &mut [1, 0]),
            Err(LibRmError::RmStatus(NvStatus::INVALID_PARAM_STRUCT)));
        rm.rm_control(group, schedule, 0, &mut [1, 0, 0]).unwrap();
        assert_eq!(rm.rm_control(channel, schedule, 0, &mut [1, 0, 0]),
            Err(LibRmError::RmStatus(NvStatus::NOT_SUPPORTED)));
        assert_eq!(rm.rm_control(channel, token, 0, &mut [0; 3]),
            Err(LibRmError::RmStatus(NvStatus::INVALID_PARAM_STRUCT)));
        assert_eq!(rm.rm_control(group, token, 0, &mut [0; 4]),
            Err(LibRmError::RmStatus(NvStatus::NOT_SUPPORTED)));
        let mut reply = [0; 4];
        rm.rm_control(channel, token, 0, &mut reply).unwrap();
        assert_eq!(u32::from_le_bytes(reply), 0x005a_0000 | params.cid);
        assert_ne!(u32::from_le_bytes(reply), params.cid);
    }

    #[test]
    fn mock_events_dup_share_and_errors() {
        let mut rm = RmSession::connect_mock();
        assert!(matches!(
            rm.alloc_device(0),
            Err(LibRmError::InvalidArgument(_))
        ));

        let h_client = rm.alloc_root().unwrap();
        let h_dev = rm.alloc_device(0).unwrap();
        let (h_sys, _) = rm.alloc_sysmem(h_dev, 4096).unwrap();

        rm.share_object(h_sys, h_client, 0, 1, 1).unwrap();
        let h_dup = rm.dup_object(h_dev, h_client, h_sys, 0).unwrap();
        assert_ne!(h_dup, h_sys);

        let ev_id = rm.alloc_os_event(h_dev).unwrap();
        rm.transport_mut().push_mock_event(vec![1, 2, 3, 4]);
        let mut buf = [0u8; 32];
        let (n, more) = rm.get_event_data(&mut buf).unwrap();
        assert_eq!(n, 4);
        assert!(!more);
        assert_eq!(&buf[..4], &[1, 2, 3, 4]);
        rm.free_os_event(h_dev, ev_id).unwrap();

        let err = rm.rm_free(h_dev, 0xdead_beef).unwrap_err();
        assert_eq!(err, LibRmError::RmStatus(NvStatus::OBJECT_NOT_FOUND));
        rm.rm_free(0, h_client).unwrap();
    }

    #[cfg(feature = "cabi")]
    #[test]
    fn cabi_mock_smoke() {
        use crate::cabi::*;
        use nvd_uapi::{CardInfo, RmAlloc, RmFree, CLASS_ROOT_CLIENT};

        // SAFETY: Exercise C ABI wrappers against `MockTransport`.
        unsafe {
            let handle = nvd_rm_open_mock();
            assert!(!handle.is_null());

            let mut cards = [CardInfo::default(); 4];
            let mut count = 0usize;
            let st = nvd_rm_card_info(handle, cards.as_mut_ptr(), cards.len(), &mut count);
            assert_eq!(st, 0);
            assert_eq!(count, 1);
            assert_eq!(cards[0].pci_info.device_id, 0x1f08);

            let mut alloc = RmAlloc {
                h_root: 0x42,
                h_parent: 0,
                h_new: 0x42,
                class: CLASS_ROOT_CLIENT,
                ..Default::default()
            };
            assert_eq!(nvd_rm_alloc(handle, &mut alloc, core::ptr::null_mut()), 0);
            assert!(!nvd_rm_mock_fail_next_control(core::ptr::null_mut(), 0x1234, 0x56));
            assert!(!nvd_rm_mock_fail_next_control(handle, 0x1234, 0));
            assert!(nvd_rm_mock_fail_next_control(handle, 0x1234, 0x56));
            let mut control = nvd_uapi::RmControl {
                h_client: alloc.h_root, h_object: alloc.h_new, cmd: 0x1234, ..Default::default()
            };
            // Unrelated commands do not consume the pending matching failure.
            control.cmd = 0x4321;
            assert_eq!(nvd_rm_control(handle, &mut control, core::ptr::null_mut()), NvStatus::NOT_SUPPORTED.0);
            control.cmd = 0x1234;
            assert_eq!(nvd_rm_control(handle, &mut control, core::ptr::null_mut()), 0x56);
            assert_eq!(nvd_rm_control(handle, &mut control, core::ptr::null_mut()), NvStatus::NOT_SUPPORTED.0);
            let mut free = RmFree {
                h_root: alloc.h_root,
                h_parent: 0,
                h_object: alloc.h_new,
                status: 0,
            };
            assert_eq!(nvd_rm_free(handle, &mut free), 0);
            nvd_rm_close(handle);
        }
    }
}
