//! Little-endian R580 display RM parameter payloads.

use core::mem::size_of;

/// Parameters shared by the request and response of an in-place RM control.
pub trait RmControl: Sized {
    const COMMAND: u32;
    type Payload: AsRef<[u8]> + AsMut<[u8]>;

    fn encode(&self) -> Self::Payload;
    fn decode(bytes: &Self::Payload) -> Self;
}

macro_rules! control {
    ($(#[$doc:meta])* $name:ident, $command:literal, $size:literal,
        { $($field:ident : $ty:ident @ $offset:literal),+ $(,)? }
    ) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
        pub struct $name {
            $(pub $field: $ty,)+
        }

        impl RmControl for $name {
            const COMMAND: u32 = $command;
            type Payload = [u8; $size];

            fn encode(&self) -> Self::Payload {
                let mut bytes = [0; $size];
                $(bytes[$offset..$offset + size_of::<$ty>()]
                    .copy_from_slice(&self.$field.to_le_bytes());)+
                bytes
            }

            fn decode(bytes: &Self::Payload) -> Self {
                Self {
                    $($field: <$ty>::from_le_bytes(
                        bytes[$offset..$offset + size_of::<$ty>()]
                            .try_into()
                            .expect("fixed field width")
                    ),)+
                }
            }
        }
    };
}

// reference/nvdriver/kernel-open/nvidia-modeset/nvidia_rs_modeset.c:322–339,514–566.
control!(GetNumHeads, 0x0073_0102, 12, {
    subdevice_instance: u32 @ 0x00,
    flags: u32 @ 0x04,
    num_heads: u32 @ 0x08,
});
control!(GetSupportedDisplays, 0x0073_0107, 12, {
    subdevice_instance: u32 @ 0x00,
    display_mask: u32 @ 0x04,
    display_mask_ddc: u32 @ 0x08,
});
control!(GetConnectState, 0x0073_0108, 16, {
    subdevice_instance: u32 @ 0x00,
    flags: u32 @ 0x04,
    display_mask: u32 @ 0x08,
    retry_time_ms: u32 @ 0x0c,
});
// R580 ctrl0073system.h: NV0073_CTRL_SYSTEM_GET_ACTIVE_PARAMS.
control!(GetActiveDisplay, 0x0073_010c, 16, {
    subdevice_instance: u32 @ 0x00,
    head: u32 @ 0x04,
    flags: u32 @ 0x08,
    display_id: u32 @ 0x0c,
});
// R580 ctrl0073specific.h: one output head mask per hardware window.
control!(GetHeadWindowAssignment, 0x0073_02ad, 36, {
    subdevice_instance: u32 @ 0x00,
    head_masks: u64 @ 0x04, // The first eight byte masks cover the TU106 windows.
});
control!(GetType, 0x0073_0240, 12, {
    subdevice_instance: u32 @ 0x00,
    display_id: u32 @ 0x04,
    display_type: u32 @ 0x08,
});
control!(DfpGetInfo, 0x0073_1140, 16, {
    subdevice_instance: u32 @ 0x00,
    display_id: u32 @ 0x04,
    flags: u32 @ 0x08,
    uhbr_supported_by_dfp: u32 @ 0x0c,
});

pub const EDID_MAX_BYTES: usize = 2048;
const EDID_DATA_OFFSET: usize = 0x10;
pub const EDID_PAYLOAD_BYTES: usize = EDID_DATA_OFFSET + EDID_MAX_BYTES;

/// GET_EDID_V2 header. The 2 KiB data area is borrowed when decoding a reply.
/// nvidia_rs_modeset.c:541–547,1680–1704 and nv_rs_kms_abi.h:18.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GetEdid {
    pub subdevice_instance: u32,
    pub display_id: u32,
    pub buffer_size: u32,
    pub flags: u32,
}

impl GetEdid {
    pub const COMMAND: u32 = 0x0073_0245;

    pub fn encode(&self, bytes: &mut [u8; EDID_PAYLOAD_BYTES]) {
        bytes.fill(0);
        write_u32(bytes, 0x00, self.subdevice_instance);
        write_u32(bytes, 0x04, self.display_id);
        write_u32(bytes, 0x08, self.buffer_size);
        write_u32(bytes, 0x0c, self.flags);
    }

    pub fn decode(bytes: &[u8; EDID_PAYLOAD_BYTES]) -> Option<(Self, &[u8])> {
        let header = Self {
            subdevice_instance: read_u32(bytes, 0x00),
            display_id: read_u32(bytes, 0x04),
            buffer_size: read_u32(bytes, 0x08),
            flags: read_u32(bytes, 0x0c),
        };
        let data = bytes[EDID_DATA_OFFSET..].get(..header.buffer_size as usize)?;
        Some((header, data))
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Connector {
    pub index: u32,
    pub connector_type: u32,
    pub location: u32,
}

impl Connector {
    pub fn is_display_port(self) -> bool {
        // nvidia_rs_modeset.c:341–347,1512–1521.
        matches!(self.connector_type, 0x46 | 0x47)
    }

    pub fn is_hdmi(self) -> bool {
        // nvidia_rs_modeset.c:341–347,1512–1521.
        matches!(self.connector_type, 0x61 | 0x63)
    }
}

/// nvidia_rs_modeset.c:549–563,1634–1641.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GetConnectorData {
    pub subdevice_instance: u32,
    pub display_id: u32,
    pub flags: u32,
    pub ddc_partners: u32,
    pub count: u32,
    pub data: [Connector; 4],
    pub platform: u32,
}

impl GetConnectorData {
    pub fn connectors(&self) -> Option<&[Connector]> {
        self.data.get(..self.count as usize)
    }
}

impl RmControl for GetConnectorData {
    const COMMAND: u32 = 0x0073_0250;
    type Payload = [u8; 72];

    fn encode(&self) -> Self::Payload {
        let mut bytes = [0; 72];
        write_u32(&mut bytes, 0x00, self.subdevice_instance);
        write_u32(&mut bytes, 0x04, self.display_id);
        write_u32(&mut bytes, 0x08, self.flags);
        write_u32(&mut bytes, 0x0c, self.ddc_partners);
        write_u32(&mut bytes, 0x10, self.count);
        for (index, entry) in self.data.iter().enumerate() {
            let offset = 0x14 + index * 12;
            write_u32(&mut bytes, offset, entry.index);
            write_u32(&mut bytes, offset + 4, entry.connector_type);
            write_u32(&mut bytes, offset + 8, entry.location);
        }
        write_u32(&mut bytes, 0x44, self.platform);
        bytes
    }

    fn decode(bytes: &Self::Payload) -> Self {
        Self {
            subdevice_instance: read_u32(bytes, 0x00),
            display_id: read_u32(bytes, 0x04),
            flags: read_u32(bytes, 0x08),
            ddc_partners: read_u32(bytes, 0x0c),
            count: read_u32(bytes, 0x10),
            data: core::array::from_fn(|index| {
                let offset = 0x14 + index * 12;
                Connector {
                    index: read_u32(bytes, offset),
                    connector_type: read_u32(bytes, offset + 4),
                    location: read_u32(bytes, offset + 8),
                }
            }),
            platform: read_u32(bytes, 0x44),
        }
    }
}

// nvidia_rs_modeset.c:2414–2452,2683–2698 and public ctrl0073specific.h.
control!(GetOrInfo, 0x0073_028b, 56, {
    subdevice_instance: u32 @ 0x00,
    display_id: u32 @ 0x04,
    index: u32 @ 0x08,
    or_type: u32 @ 0x0c,
    protocol: u32 @ 0x10,
    dither_type: u32 @ 0x14,
    dither_algo: u32 @ 0x18,
    location: u32 @ 0x1c,
    root_port_id: u32 @ 0x20,
    dcb_index: u32 @ 0x24,
    vbios_address: u64 @ 0x28,
    lit_by_vbios: u8 @ 0x30,
    dynamic_display: u8 @ 0x31,
});
control!(SetMonitorPower, 0x0073_0295, 20, {
    subdevice_instance: u32 @ 0x00,
    display_id: u32 @ 0x04,
    power_state: u32 @ 0x08,
    head: u32 @ 0x0c,
    force_monitor_state: u8 @ 0x10,
});
// nvidia_rs_modeset.c:2398–2413 and public ctrl0073specific.h.
control!(SetHdmiEnable, 0x0073_0273, 12, {
    subdevice_instance: u32 @ 0x00,
    display_id: u32 @ 0x04,
    enable: u8 @ 0x08,
});
// Public R580 ctrl0073specific.h: NV0073_CTRL_SPECIFIC_SET_HDMI_SINK_CAPS_PARAMS.
control!(SetHdmiSinkCaps, 0x0073_0293, 12, {
    subdevice_instance: u32 @ 0x00,
    display_id: u32 @ 0x04,
    caps: u32 @ 0x08,
});

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SorAssignment {
    pub display_mask: u32,
    pub sor_type: u32,
}

/// nvidia_rs_modeset.c:2369–2395 and public ctrl0073dfp.h (both assignment arrays).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DfpAssignSor {
    pub subdevice_instance: u32,
    pub display_id: u32,
    pub sor_exclude_mask: u8,
    pub slave_display_id: u32,
    pub force_sublink_config: u32,
    pub is_two_head_one_or: u8,
    pub assignments: [u32; 4],
    pub tagged_assignments: [SorAssignment; 4],
    pub reserved_sor_mask: u8,
    pub flags: u32,
}

impl DfpAssignSor {
    pub fn single_stream_sor(&self, display_id: u32) -> Option<u8> {
        if !display_id.is_power_of_two() {
            return None;
        }
        let tagged = self
            .tagged_assignments
            .iter()
            .position(|item| matches!(item.sor_type, 1 | 2) && item.display_mask & display_id != 0)
            .map(|index| index as u8);
        if tagged.is_some()
            || self
                .tagged_assignments
                .iter()
                .any(|item| item.display_mask != 0)
        {
            return tagged;
        }
        // The R580 header also defines the legacy display mask array at +0x18.
        let mut matched =
            (0..self.assignments.len()).filter(|&index| self.assignments[index] & display_id != 0);
        let index = matched.next()?;
        matched.next().is_none().then_some(index as u8)
    }
}

impl RmControl for DfpAssignSor {
    const COMMAND: u32 = 0x0073_1152;
    type Payload = [u8; 80];

    fn encode(&self) -> Self::Payload {
        let mut bytes = [0; 80];
        write_u32(&mut bytes, 0x00, self.subdevice_instance);
        write_u32(&mut bytes, 0x04, self.display_id);
        bytes[0x08] = self.sor_exclude_mask;
        write_u32(&mut bytes, 0x0c, self.slave_display_id);
        write_u32(&mut bytes, 0x10, self.force_sublink_config);
        bytes[0x14] = self.is_two_head_one_or;
        for (index, entry) in self.tagged_assignments.iter().enumerate() {
            write_u32(&mut bytes, 0x18 + index * 4, self.assignments[index]);
            write_u32(&mut bytes, 0x28 + index * 8, entry.display_mask);
            write_u32(&mut bytes, 0x2c + index * 8, entry.sor_type);
        }
        bytes[0x48] = self.reserved_sor_mask;
        write_u32(&mut bytes, 0x4c, self.flags);
        bytes
    }

    fn decode(bytes: &Self::Payload) -> Self {
        Self {
            subdevice_instance: read_u32(bytes, 0x00),
            display_id: read_u32(bytes, 0x04),
            sor_exclude_mask: bytes[0x08],
            slave_display_id: read_u32(bytes, 0x0c),
            force_sublink_config: read_u32(bytes, 0x10),
            is_two_head_one_or: bytes[0x14],
            assignments: core::array::from_fn(|index| read_u32(bytes, 0x18 + index * 4)),
            tagged_assignments: core::array::from_fn(|index| SorAssignment {
                display_mask: read_u32(bytes, 0x28 + index * 8),
                sor_type: read_u32(bytes, 0x2c + index * 8),
            }),
            reserved_sor_mask: bytes[0x48],
            flags: read_u32(bytes, 0x4c),
        }
    }
}

// nvidia_rs_modeset.c:2583–2680 and public ctrl0073dp.h/ctrl0073common.h.
control!(DpControl, 0x0073_1343, 28, {
    subdevice_instance: u32 @ 0x00,
    display_id: u32 @ 0x04,
    command: u32 @ 0x08,
    data: u32 @ 0x0c,
    errors: u32 @ 0x10,
    retry_time_ms: u32 @ 0x14,
    eight_lane_dpcd_base: u32 @ 0x18,
});
// R580.178.04 ctrl0073dp.h: NV0073_CTRL_DP_GET_LINK_CONFIG_PARAMS.
control!(DpGetLinkConfig, 0x0073_1360, 24, {
    subdevice_instance: u32 @ 0x00,
    display_id: u32 @ 0x04,
    lanes: u32 @ 0x08,
    link_bw: u32 @ 0x0c,
    dp2_link_bw: u32 @ 0x10,
    fec_enabled: u8 @ 0x14,
});
control!(DpGetCaps, 0x0073_1369, 60, {
    subdevice_instance: u32 @ 0x00,
    sor: u32 @ 0x04,
    max_link_rate: u32 @ 0x08,
    dp_versions: u32 @ 0x0c,
    uhbr_supported_by_gpu: u32 @ 0x10,
    multistream_supported: u8 @ 0x14,
    stream_cloning_enabled: u8 @ 0x15,
    increased_watermark_limits: u8 @ 0x16,
    pc2_disabled: u8 @ 0x17,
    single_head_mst_supported: u8 @ 0x18,
    fec_supported: u8 @ 0x19,
    train_phy_repeater: u8 @ 0x1a,
    override_link_bandwidth: u8 @ 0x1b,
    use_rg_flush_sequence: u8 @ 0x1c,
    downspread_supported: u8 @ 0x1d,
    avoid_hbr3: u8 @ 0x1e,
    tunneling_workaround: u8 @ 0x1f,
    dsc_supported: u8 @ 0x20,
    dsc_color_format_mask: u32 @ 0x24,
    dsc_line_buffer_kb: u32 @ 0x28,
    dsc_rate_buffer_kb: u32 @ 0x2c,
    dsc_bpp_precision: u32 @ 0x30,
    dsc_max_horizontal_slices: u32 @ 0x34,
    dsc_line_buffer_bit_depth: u32 @ 0x38,
});

/// DP_AUXCH_CTRL native receiver-capability reads, from public ctrl0073dp.h:151–166.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DpAux {
    pub subdevice_instance: u32,
    pub display_id: u32,
    pub address_only: u8,
    pub command: u32,
    pub address: u32,
    pub data: [u8; 16],
    pub size: u32,
    pub reply_type: u32,
    pub retry_time_ms: u32,
}

impl RmControl for DpAux {
    const COMMAND: u32 = 0x0073_1341;
    type Payload = [u8; 48];

    fn encode(&self) -> Self::Payload {
        let mut bytes = [0; 48];
        write_u32(&mut bytes, 0x00, self.subdevice_instance);
        write_u32(&mut bytes, 0x04, self.display_id);
        bytes[0x08] = self.address_only;
        write_u32(&mut bytes, 0x0c, self.command);
        write_u32(&mut bytes, 0x10, self.address);
        bytes[0x14..0x24].copy_from_slice(&self.data);
        write_u32(&mut bytes, 0x24, self.size);
        write_u32(&mut bytes, 0x28, self.reply_type);
        write_u32(&mut bytes, 0x2c, self.retry_time_ms);
        bytes
    }

    fn decode(bytes: &Self::Payload) -> Self {
        Self {
            subdevice_instance: read_u32(bytes, 0x00),
            display_id: read_u32(bytes, 0x04),
            address_only: bytes[0x08],
            command: read_u32(bytes, 0x0c),
            address: read_u32(bytes, 0x10),
            data: bytes[0x14..0x24].try_into().expect("fixed AUX data width"),
            size: read_u32(bytes, 0x24),
            reply_type: read_u32(bytes, 0x28),
            retry_time_ms: read_u32(bytes, 0x2c),
        }
    }
}

// nvidia_rs_modeset.c:2483–2500 and public ctrl5070or.h:543–555.
control!(SetSorFlushMode, 0x5070_0457, 20, {
    subdevice_instance: u32 @ 0x00,
    sor: u32 @ 0x04,
    enable: u8 @ 0x08,
    immediate: u8 @ 0x09,
    head_mask: u32 @ 0x0c,
    force_rg_div: u8 @ 0x10,
    use_bfm: u8 @ 0x11,
    fire_and_forget: u8 @ 0x12,
});

pub(crate) const INTERNAL_DISPLAY_CHANNEL_PUSHBUFFER: u32 = 0x2080_0a58;

/// gsp_route.rs:5465–5585. The Stage 2 DMA ring lives in coherent system memory.
pub(crate) fn display_channel_pushbuffer(
    class: u32,
    instance: u8,
    address: u64,
    limit: u64,
) -> [u8; 56] {
    let mut bytes = [0; 56];
    write_u32(&mut bytes, 0x00, 1); // System address space.
    bytes[0x08..0x10].copy_from_slice(&address.to_le_bytes());
    bytes[0x10..0x18].copy_from_slice(&limit.to_le_bytes());
    write_u32(&mut bytes, 0x18, 1); // CPU mappings are write-back, so snoop.
    write_u32(&mut bytes, 0x1c, class);
    write_u32(&mut bytes, 0x20, u32::from(instance));
    bytes[0x24] = 1; // Valid.
    write_u32(&mut bytes, 0x28, 3); // SYS_COH aperture.
    bytes
}

/// nvidia_rs_modeset.c:443–455,1128–1160 (Core and Window 0).
pub(crate) fn dma_channel_alloc(instance: u8, context_dma: u32) -> [u8; 40] {
    let mut bytes = [0; 40];
    write_u32(&mut bytes, 0, u32::from(instance));
    write_u32(&mut bytes, 0x04, context_dma);
    bytes
}

/// gsp_route.rs:set_disp_channel_pushbuf and nvidia_rs_modeset.c:457–461.
pub(crate) fn cursor_channel(head: u8) -> ([u8; 56], [u8; 16]) {
    let mut physical = [0; 56];
    let mut alloc = [0; 16];
    write_u32(&mut physical, 0x1c, crate::pushbuf::NVC57A);
    write_u32(&mut physical, 0x20, u32::from(head));
    write_u32(&mut alloc, 0, u32::from(head));
    (physical, alloc)
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(
        bytes[offset..offset + 4]
            .try_into()
            .expect("fixed RM field width"),
    )
}

fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
