use crate::edid::{AxisTiming, Edid, EdidError, PhysicalSize, SyncPolarity, TimingSource};
use crate::instmem::*;
use crate::modeset::*;
use crate::pushbuf::*;
use crate::rm_ctrl::*;
use std::{vec, vec::Vec};

const DTD_240: [u8; 18] = [
    0x08, 0xe8, 0x80, 0x18, 0x71, 0x38, 0x2d, 0x40, 0x58, 0x2c, 0x45, 0, 0x15, 0x2c, 0x21, 0, 0,
    0x1a,
];

fn checksum_block(block: &mut [u8]) {
    let last = block.len() - 1;
    block[last] = 0u8.wrapping_sub(block[..last].iter().copied().fold(0, u8::wrapping_add));
}

fn base_edid(extensions: u8, preferred_240hz: bool) -> [u8; 128] {
    let mut base = [0; 128];
    base[..8].copy_from_slice(&[0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0]);
    base[8..12].copy_from_slice(&[0x4c, 0x2d, 0x34, 0x12]);
    base[18..25].copy_from_slice(&[1, 4, 0xa5, 53, 30, 120, 2]);
    base[54..72].copy_from_slice(&DTD_240);
    if !preferred_240hz {
        base[54..56].copy_from_slice(&14850u16.to_le_bytes());
    }
    base[126] = extensions;
    checksum_block(&mut base);
    base
}

fn cta_edid() -> [u8; 256] {
    let mut edid = [0; 256];
    edid[..128].copy_from_slice(&base_edid(1, false));
    let cta = &mut edid[128..];
    cta[..7].copy_from_slice(&[2, 3, 7, 1, 0x42, 16, 31]);
    cta[7..25].copy_from_slice(&DTD_240);
    checksum_block(cta);
    edid
}

fn display_id_edid(type_vii: bool, block_revision: u8) -> [u8; 256] {
    let mut edid = [0; 256];
    edid[..128].copy_from_slice(&base_edid(1, false));
    let ext = &mut edid[128..];
    let version = if type_vii { 0x20 } else { 0x13 };
    let tag = if type_vii { 0x22 } else { 0x03 };
    ext[..8].copy_from_slice(&[0x70, version, 23, 3, 0, tag, block_revision, 20]);
    let clock: u32 = if type_vii { 593_999 } else { 59_399 };
    ext[8..11].copy_from_slice(&clock.to_le_bytes()[..3]);
    ext[11] = 0x80;
    for (field, value) in [1919u16, 279, 0x8000 | 87, 43, 1079, 44, 3, 4]
        .into_iter()
        .enumerate()
    {
        let start = 12 + field * 2;
        ext[start..start + 2].copy_from_slice(&value.to_le_bytes());
    }
    checksum_block(&mut ext[1..=28]);
    checksum_block(ext);
    edid
}

#[test]
fn edid_base_240hz_decodes_full_raster_and_image_size() {
    let bytes = base_edid(0, true);
    let edid = Edid::parse(&bytes).unwrap();
    assert_eq!(edid.block(0), Some(bytes.as_slice()));
    assert_eq!(edid.block(1), None);
    assert_eq!(edid.manufacturer_id, 0x4c2d);
    assert_eq!(edid.product_code, 0x1234);
    let mode = edid.preferred_timing().unwrap();
    assert_eq!(mode.source, TimingSource::Base);
    assert!(mode.preferred);
    let timing = mode.timing;
    assert_eq!(timing.pixel_clock_hz, 594_000_000);
    assert_eq!(timing.refresh_millihz(), Some(240_000));
    assert_eq!(
        timing.horizontal,
        AxisTiming {
            active: 1920,
            front_porch: 88,
            sync_width: 44,
            back_porch: 148,
        }
    );
    assert_eq!(
        timing.vertical,
        AxisTiming {
            active: 1080,
            front_porch: 4,
            sync_width: 5,
            back_porch: 36,
        }
    );
    assert_eq!(
        timing.size_mm,
        Some(PhysicalSize {
            width_mm: 533,
            height_mm: 300
        })
    );
    assert_eq!(
        timing.polarity,
        Some(SyncPolarity {
            positive_hsync: true,
            positive_vsync: false,
        })
    );
    assert!(!timing.interlaced);
}

#[test]
fn cta_native_and_display_id_detailed_modes() {
    let edid = Edid::parse(&cta_edid()).unwrap();
    assert_eq!(
        edid.preferred_timing().unwrap().timing.refresh_millihz(),
        Some(60_000)
    );
    assert_eq!(edid.modes[1].source, TimingSource::Cta);
    assert!(edid.modes[1].preferred);
    assert_eq!(edid.modes[1].timing.refresh_millihz(), Some(240_000));

    for type_vii in [false, true] {
        let edid = Edid::parse(&display_id_edid(type_vii, 0)).unwrap();
        let section = &edid.display_id[0];
        assert_eq!(section.block, 1);
        assert_eq!(section.product_type, 3);
        assert_eq!(
            (section.version, section.revision),
            if type_vii { (2, 0) } else { (1, 3) }
        );
        assert_eq!(edid.modes[1].source, TimingSource::DisplayId);
        assert!(edid.modes[1].preferred);
        let timing = edid.modes[1].timing;
        assert_eq!(timing.refresh_millihz(), Some(240_000));
        assert_eq!(timing.horizontal.total(), 2200);
        assert_eq!(timing.vertical.total(), 1125);
        assert_eq!(timing.polarity, edid.modes[0].timing.polarity);
    }

    let edid = Edid::parse(&display_id_edid(true, 2)).unwrap();
    assert!(!edid.modes[1].preferred);
    assert!(edid.modes[1].timing.ycbcr420_only);
}

#[test]
fn edid_rejects_bad_lengths_checksums_and_timing() {
    let mut base = base_edid(0, true);
    base[55] ^= 1;
    assert_eq!(
        Edid::parse(&base).unwrap_err(),
        EdidError::Checksum { block: 0 }
    );

    let mut ext = cta_edid();
    assert_eq!(Edid::parse(&ext[..128]).unwrap_err(), EdidError::BlockCount);
    ext[150] ^= 1;
    assert_eq!(
        Edid::parse(&ext).unwrap_err(),
        EdidError::Checksum { block: 1 }
    );
    ext[130] = 3;
    checksum_block(&mut ext[128..]);
    assert_eq!(
        Edid::parse(&ext).unwrap_err(),
        EdidError::InvalidCta { block: 1 }
    );

    let mut ext = display_id_edid(false, 0);
    ext[143] ^= 1;
    checksum_block(&mut ext[128..]);
    assert_eq!(
        Edid::parse(&ext).unwrap_err(),
        EdidError::DisplayIdChecksum { block: 1 }
    );

    let mut base = base_edid(0, true);
    base[65] = 0x30; // Horizontal pulse exceeds the horizontal blanking.
    checksum_block(&mut base);
    assert_eq!(
        Edid::parse(&base).unwrap_err(),
        EdidError::InvalidTiming { block: 0 }
    );
}

fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn put(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

#[test]
fn rm_display_control_ids_and_wire_offsets() {
    assert_eq!(GetNumHeads::COMMAND, 0x0073_0102);
    let heads = GetNumHeads {
        subdevice_instance: 1,
        flags: 2,
        num_heads: 4,
    };
    assert_eq!(heads.encode(), [1, 0, 0, 0, 2, 0, 0, 0, 4, 0, 0, 0]);
    assert_eq!(GetNumHeads::decode(&heads.encode()), heads);
    assert_eq!(GetSupportedDisplays::COMMAND, 0x0073_0107);
    assert_eq!(GetConnectState::COMMAND, 0x0073_0108);
    let connect = GetConnectState {
        display_mask: 0x1234,
        retry_time_ms: 25,
        ..Default::default()
    };
    assert_eq!(word(&connect.encode(), 8), 0x1234);
    assert_eq!(word(&connect.encode(), 12), 25);
    assert_eq!(GetConnectState::decode(&connect.encode()), connect);
    assert_eq!(GetType::COMMAND, 0x0073_0240);
    assert_eq!(GetConnectorData::COMMAND, 0x0073_0250);
    assert_eq!(DfpGetInfo::COMMAND, 0x0073_1140);
    let dfp = DfpGetInfo {
        display_id: 1 << 4,
        flags: 3,
        ..Default::default()
    };
    assert_eq!(word(&dfp.encode(), 8), 3);
    assert_eq!(dfp.encode().len(), 16);

    assert_eq!(DfpAssignSor::COMMAND, 0x0073_1152);
    let mut assign = DfpAssignSor {
        display_id: 0x10,
        sor_exclude_mask: 2,
        flags: 1,
        ..Default::default()
    };
    assign.assignments[3] = 0x10;
    assign.tagged_assignments[3] = SorAssignment {
        display_mask: 0x10,
        sor_type: 1,
    };
    let payload = assign.encode();
    assert_eq!(payload.len(), 80);
    assert_eq!(&payload[8..12], &[2, 0, 0, 0]);
    assert_eq!(word(&payload, 0x24), 0x10);
    assert_eq!(word(&payload, 0x40), 0x10);
    assert_eq!(word(&payload, 0x44), 1);
    assert_eq!(word(&payload, 0x4c), 1);
    assert_eq!(
        DfpAssignSor::decode(&payload).single_stream_sor(0x10),
        Some(3)
    );
    assign.tagged_assignments = [SorAssignment::default(); 4];
    assert_eq!(assign.single_stream_sor(0x10), Some(3));
    assign.assignments[0] = 0x10;
    assert_eq!(assign.single_stream_sor(0x10), None);

    assert_eq!(DpControl::COMMAND, 0x0073_1343);
    let train = DpControl {
        display_id: 0x10,
        command: 0x83,
        data: 0x4_1404,
        ..Default::default()
    };
    assert_eq!(train.encode().len(), 28);
    assert_eq!(word(&train.encode(), 8), 0x83);
    assert_eq!(word(&train.encode(), 12), 0x4_1404);
    assert_eq!(DpGetCaps::COMMAND, 0x0073_1369);
    let caps = DpGetCaps {
        max_link_rate: 4,
        dsc_line_buffer_bit_depth: 12,
        ..Default::default()
    };
    assert_eq!(caps.encode().len(), 60);
    assert_eq!(word(&caps.encode(), 8), 4);
    assert_eq!(word(&caps.encode(), 0x38), 12);
    assert_eq!(DpGetCaps::decode(&caps.encode()), caps);

    assert_eq!(SetSorFlushMode::COMMAND, 0x5070_0457);
    let exit = SetSorFlushMode {
        sor: 3,
        immediate: 1,
        head_mask: 1,
        ..Default::default()
    };
    assert_eq!(exit.encode().len(), 20);
    assert_eq!(&exit.encode()[8..12], &[0, 1, 0, 0]);
    assert_eq!(word(&exit.encode(), 12), 1);
    assert_eq!(SetSorFlushMode::decode(&exit.encode()), exit);
}

#[test]
fn rm_edid_is_a_fixed_2064_byte_payload_with_a_bounded_reply() {
    assert_eq!(GetEdid::COMMAND, 0x0073_0245);
    let mut payload = [0xff; EDID_PAYLOAD_BYTES];
    let request = GetEdid {
        subdevice_instance: 0,
        display_id: 8,
        buffer_size: 2048,
        flags: 0,
    };
    request.encode(&mut payload);
    assert_eq!(payload.len(), 2064);
    assert_eq!(word(&payload, 4), 8);
    assert_eq!(word(&payload, 8), 2048);
    assert!(payload[16..].iter().all(|&value| value == 0));
    let edid = base_edid(0, true);
    payload[16..144].copy_from_slice(&edid);
    put(&mut payload, 8, 128);
    assert_eq!(GetEdid::decode(&payload).unwrap().1, &edid);
    put(&mut payload, 8, 2049);
    assert!(GetEdid::decode(&payload).is_none());
}

#[derive(Default)]
struct InstanceIo {
    writes: Vec<(u32, Vec<u32>)>,
    flushes: usize,
    fail_flush: bool,
}

impl InstMemIo for InstanceIo {
    type Error = BackendError;

    fn write_instmem(&mut self, offset: u32, words: &[u32]) -> Result<(), BackendError> {
        assert!(offset + (words.len() as u32) * 4 <= INSTANCE_BYTES);
        self.writes.push((offset, words.to_vec()));
        Ok(())
    }

    fn flush_instmem(&mut self) -> Result<(), BackendError> {
        self.flushes += 1;
        if self.fail_flush {
            Err(BackendError(1))
        } else {
            Ok(())
        }
    }
}

const VRAM: DmaRange = DmaRange {
    base: 0x0120_0000,
    bytes: 0x2000,
    aperture: Aperture::Vram,
    contiguous: true,
};
const KEY: BindingKey = BindingKey {
    client: 0xc1d0_0001,
    context_dma: 0x3bb,
    channel: 1,
};

#[test]
fn context_dma_descriptor_words_and_contiguity_checks() {
    assert_eq!(
        ContextDma::pitch(VRAM, false).unwrap().words(),
        &[0x5, 0x0001_2000, 0, 0x0001_201f, 0]
    );
    let system = DmaRange {
        base: 0x0001_0000_1234_5000,
        bytes: 0x1000,
        aperture: Aperture::CoherentSystem,
        contiguous: true,
    };
    assert_eq!(
        ContextDma::pitch(system, true).unwrap().words(),
        &[0x3, 0x0012_3450, 0x100, 0x0012_345f, 0x100]
    );
    assert_eq!(
        ContextDma::pitch(
            DmaRange {
                contiguous: false,
                ..VRAM
            },
            false
        ),
        Err(DescriptorError::NonContiguous)
    );
    for bad in [
        DmaRange {
            base: VRAM.base + 256,
            ..VRAM
        },
        DmaRange { bytes: 0, ..VRAM },
        DmaRange { bytes: 257, ..VRAM },
        DmaRange {
            base: u64::MAX - 0xfff,
            ..VRAM
        },
    ] {
        assert_eq!(
            ContextDma::pitch(bad, false),
            Err(DescriptorError::InvalidRange)
        );
    }
}

#[test]
fn instmem_hash_wraps_shares_descriptors_and_reuses_removed_bucket() {
    let mut io = InstanceIo::default();
    let mut memory = InstMem::new();
    let descriptor = ContextDma::pitch(VRAM, false).unwrap();
    let collision = BindingKey {
        context_dma: 0x7ba,
        ..KEY
    };
    assert_eq!(KEY.hash_bucket(), 1023);
    assert_eq!(collision.hash_bucket(), KEY.hash_bucket());
    let first = memory.bind(&mut io, KEY, descriptor).unwrap();
    assert_eq!(first.hash_offset(), 0x1ff8);
    assert_eq!(first.descriptor_offset(), 0x2000);
    assert_eq!(
        io.writes,
        vec![
            (0x2000, descriptor.words().to_vec()),
            (0x1ff8, vec![0x3bb, 0x0240_0001])
        ]
    );
    assert_eq!(memory.bind(&mut io, KEY, descriptor).unwrap(), first);
    assert_eq!(io.flushes, 1);
    let second = memory.bind(&mut io, collision, descriptor).unwrap();
    assert_eq!(second.hash_bucket, 0);
    assert_eq!(second.descriptor_index, 0x101);

    let shared_key = BindingKey { channel: 2, ..KEY };
    let shared = memory.bind(&mut io, shared_key, descriptor).unwrap();
    assert_eq!(shared.descriptor_index, first.descriptor_index);
    assert_eq!(io.writes.last().unwrap().0, shared.hash_offset());
    memory.unbind(&mut io, KEY).unwrap();
    assert_eq!(io.writes.last().unwrap(), &(0x1ff8, vec![0, 0]));

    let replacement = BindingKey {
        context_dma: 0x0bb9,
        ..KEY
    };
    assert_eq!(replacement.hash_bucket(), 1023);
    assert_eq!(
        memory
            .bind(&mut io, replacement, descriptor)
            .unwrap()
            .hash_bucket,
        1023
    );
    assert_eq!(memory.bind(&mut io, collision, descriptor).unwrap(), second);
    memory.unbind(&mut io, shared_key).unwrap();
    assert_eq!(
        io.writes.last().unwrap(),
        &(shared.hash_offset(), vec![0, 0])
    );
}

#[test]
fn instmem_keeps_partially_published_bindings_out_of_reuse() {
    let mut io = InstanceIo {
        fail_flush: true,
        ..Default::default()
    };
    let mut memory = InstMem::new();
    let descriptor = ContextDma::pitch(VRAM, false).unwrap();
    assert_eq!(
        memory.bind(&mut io, KEY, descriptor),
        Err(BindError::Io(BackendError(1)))
    );
    assert_eq!(io.writes.len(), 2);
    io.fail_flush = false;
    assert_eq!(
        memory.bind(&mut io, KEY, descriptor),
        Err(BindError::InstanceMemoryUnknown)
    );
    assert_eq!(
        memory.unbind(&mut io, KEY),
        Err(BindError::InstanceMemoryUnknown)
    );
    assert_eq!(io.writes.len(), 2);
}

const CORE_PACKET: [u32; CORE_MODESET_WORDS] = [
    0x40340,
    0x901,
    0x41000,
    0,
    0x41004,
    0x0001_ffff,
    0x41010,
    0x0010_0780,
    0x42020,
    0x10,
    0x42004,
    0xfc00_0049,
    0x42008,
    0,
    0x42064,
    0x0465_0898,
    0x42068,
    0x0004_002b,
    0x4206c,
    0x0028_00bf,
    0x42070,
    0x0460_083f,
    0x4200c,
    594_000_000,
    0x4201c,
    0,
    0x42028,
    594_000_000,
    0x42030,
    0x1004,
    0x42014,
    0x11,
    0x42048,
    0,
    0x4204c,
    0x0438_0780,
    0x42058,
    0x0438_0780,
    0x4205c,
    0,
    0x4209c,
    0xcf,
    0x40200,
    0,
];

#[test]
fn c57d_modeset_emits_exact_method_words() {
    let edid = Edid::parse(&base_edid(0, true)).unwrap();
    let mut packet = [0; CORE_MODESET_WORDS];
    let timing = edid.preferred_timing().unwrap().timing;
    let route = CoreRoute {
        head: 0,
        window: 0,
        sor: 2,
        display_id: 0x10,
        protocol: OutputProtocol::DpB,
    };
    assert_eq!(
        encode_core_modeset(&timing, route, &mut packet).unwrap(),
        CORE_PACKET
    );
    let mut short = [0xdeadbeef; CORE_MODESET_WORDS - 1];
    assert_eq!(
        encode_core_modeset(&timing, route, &mut short),
        Err(EncodeError::BufferTooSmall)
    );
    assert!(short.iter().all(|&value| value == 0xdeadbeef));
    assert_eq!(
        encode_core_modeset(&timing, CoreRoute { sor: 4, ..route }, &mut packet),
        Err(EncodeError::InvalidRouting)
    );
}

#[test]
fn c57e_flip_emits_pitch_and_context_relative_offset() {
    let surface = WindowSurface {
        width: 1920,
        height: 1080,
        pitch_bytes: 7680,
        format: PixelFormat::X8R8G8B8,
        context_dma: 0x1234_5678,
        offset_bytes: 0x13200,
    };
    let mut packet = [0; WINDOW_FLIP_WORDS];
    let expected = [
        0x40224,
        0x0438_0780,
        0x40228,
        0x10,
        0x4022c,
        0xe6,
        0x40230,
        0x78,
        0x40240,
        0x1234_5678,
        0x40260,
        0x132,
        0x40290,
        0,
        0x40298,
        0x0438_0780,
        0x402a4,
        0x0438_0780,
        0x402a8,
        0x11,
        0x402ec,
        0x0001_0000,
        0x40308,
        0,
        0x40400,
        0x0001_0000,
        0x40404,
        0,
        0x40408,
        0,
        0x4040c,
        0,
        0x40410,
        0,
        0x40414,
        0x0001_0000,
        0x40418,
        0,
        0x4041c,
        0,
        0x40420,
        0,
        0x40424,
        0,
        0x40428,
        0x0001_0000,
        0x4042c,
        0,
        0x40444,
        0,
        0x40528,
        0,
        0x40370,
        0,
        0x40374,
        0,
        0x40200,
        1,
    ];
    assert_eq!(encode_window_flip(&surface, &mut packet).unwrap(), expected);
    for invalid in [
        WindowSurface {
            context_dma: 0,
            ..surface
        },
        WindowSurface {
            pitch_bytes: 7681,
            ..surface
        },
        WindowSurface {
            pitch_bytes: 7616,
            ..surface
        },
        WindowSurface {
            offset_bytes: 0x13201,
            ..surface
        },
    ] {
        assert_eq!(
            encode_window_flip(&invalid, &mut packet),
            Err(EncodeError::InvalidSurface)
        );
        assert_eq!(&packet[..expected.len()], expected);
    }
}

#[test]
fn c57a_cursor_uses_signed_xy_then_update() {
    let cursor = encode_cursor_move(2, -5, 18).unwrap();
    assert_eq!(cursor.free_register, 0x6da008);
    assert_eq!(
        cursor.writes,
        [
            MmioWrite {
                offset: 0x6da208,
                value: 0x0012_fffb
            },
            MmioWrite {
                offset: 0x6da200,
                value: 0
            },
        ]
    );
    assert!(CursorMove::is_ready(2));
    assert!(!CursorMove::is_ready(0x41));
    assert!(!CursorMove::is_ready(u32::MAX));
}

const SESSION: RmSession = RmSession {
    client: 0xc1d0_0001,
    device: 2,
    subdevice: 3,
    subdevice_instance: 0,
};
const COMMON: u32 = 0x101;
const DISPLAY: u32 = 0x102;

#[derive(Debug, Eq, PartialEq)]
enum Call {
    Alloc(u32, u32),
    Control(u32, u32),
    Internal(u32),
    Memory(MemoryUse),
    InstMem,
    Flush,
    Submit(Channel),
    Delay(u32),
}

struct Mock {
    calls: Vec<Call>,
    waits: Vec<Channel>,
    memory: InstanceIo,
    packets: Vec<(Channel, Vec<u32>)>,
    edid: [u8; 256],
    allocations: u32,
    connected: bool,
    active_head: u32,
    window_masks: [u8; 8],
    retry_connect: bool,
    defer_aux: bool,
    short_aux: bool,
    sink_rate: u8,
    firmware_link: Option<[u8; 3]>,
    active_raster: Option<ActiveRaster>,
    boot_layout: Option<BootWindowLayout>,
    confirmed_boot_context: Option<u32>,
    requested_rate: u8,
    negotiated_rate: Option<u8>,
    hdmi: bool,
    training_failures: usize,
    training_status: u32,
    submit_error: Option<SubmitError>,
    window_submit_error: Option<SubmitError>,
}

impl Mock {
    fn new() -> Self {
        Self {
            calls: Vec::new(),
            waits: Vec::new(),
            memory: InstanceIo::default(),
            packets: Vec::new(),
            edid: cta_edid(),
            allocations: 0,
            connected: true,
            active_head: 0,
            window_masks: [1, 2, 4, 8, 0, 0, 0, 0],
            retry_connect: false,
            defer_aux: false,
            short_aux: false,
            sink_rate: 0x1e,
            firmware_link: None,
            active_raster: None,
            boot_layout: None,
            confirmed_boot_context: None,
            requested_rate: 0x14,
            negotiated_rate: None,
            hdmi: false,
            training_failures: 0,
            training_status: 0,
            submit_error: None,
            window_submit_error: None,
        }
    }
}

impl InstMemIo for Mock {
    type Error = BackendError;

    fn write_instmem(&mut self, offset: u32, words: &[u32]) -> Result<(), BackendError> {
        self.calls.push(Call::InstMem);
        self.memory.write_instmem(offset, words)
    }

    fn flush_instmem(&mut self) -> Result<(), BackendError> {
        self.calls.push(Call::Flush);
        self.memory.flush_instmem()
    }
}

impl DisplayBackend for Mock {
    fn rm_alloc(
        &mut self,
        client: u32,
        parent: u32,
        class: u32,
        bytes: &mut [u8],
    ) -> Result<u32, BackendError> {
        assert_eq!(client, SESSION.client);
        self.calls.push(Call::Alloc(parent, class));
        Ok(match class {
            0x0073 => COMMON,
            0xc570 => DISPLAY,
            0xc371 => 0x103,
            0xc57a => {
                assert_eq!(word(bytes, 0), self.active_head);
                assert_eq!(&bytes[4..], &[0; 12]);
                0x106
            }
            0xc57d | 0xc57e => {
                let window = class == 0xc57e;
                assert_eq!(bytes.len(), 40);
                assert_eq!(
                    word(bytes, 0),
                    if window {
                        self.window_masks
                            .iter()
                            .position(|mask| mask & (1 << self.active_head) != 0)
                            .unwrap() as u32
                    } else {
                        0
                    }
                );
                assert_eq!(word(bytes, 4), 0xa00 + u32::from(window));
                0x104 + u32::from(window)
            }
            _ => panic!("unexpected alloc {class:x}"),
        })
    }

    fn rm_control(
        &mut self,
        client: u32,
        object: u32,
        command: u32,
        bytes: &mut [u8],
    ) -> Result<u32, BackendError> {
        assert_eq!(client, SESSION.client);
        assert_eq!(word(bytes, 0), 0);
        self.calls.push(Call::Control(object, command));
        match command {
            0x0073_0102 => put(bytes, 8, 4),
            0x0073_0107 => put(bytes, 4, 0x10),
            0x0073_0108 => {
                assert_eq!(word(bytes, 8), 0x10);
                if core::mem::take(&mut self.retry_connect) {
                    put(bytes, 12, 7);
                    return Ok(0x55);
                }
                put(bytes, 8, if self.connected { 0x10 } else { 0 });
            }
            0x0073_010c => {
                assert_eq!(word(bytes, 8), 0);
                if word(bytes, 4) == self.active_head {
                    put(bytes, 12, 0x10);
                }
            }
            0x0073_02ad => {
                assert_eq!(bytes.len(), 36);
                bytes[4..12].copy_from_slice(&self.window_masks);
            }
            0x0073_0240 => put(bytes, 8, 2),
            0x0073_0250 => {
                assert_eq!(bytes.len(), 72);
                put(bytes, 0x10, 1);
                put(bytes, 0x14, 3);
                put(bytes, 0x18, if self.hdmi { 0x61 } else { 0x46 });
            }
            0x0073_0245 => {
                assert_eq!(bytes.len(), 2064);
                assert_eq!(word(bytes, 8), 2048);
                put(bytes, 8, self.edid.len() as u32);
                bytes[0x10..0x110].copy_from_slice(&self.edid);
            }
            0x0073_1152 => {
                put(bytes, 0x38, 0x10);
                put(bytes, 0x3c, 1);
            }
            0x0073_028b => {
                put(bytes, 8, 2);
                put(bytes, 0x0c, 2);
                put(bytes, 0x10, if self.hdmi { 2 } else { 9 });
            }
            0x0073_1369 => {
                assert_eq!(word(bytes, 4), 2);
                put(bytes, 8, 4);
            }
            0x0073_1360 => {
                assert_eq!(bytes.len(), 24);
                assert_eq!(word(bytes, 4), 0x10);
                if self.firmware_link.is_some() {
                    put(bytes, 8, 1);
                    put(bytes, 0x0c, 0x14);
                }
            }
            0x0073_1341 => {
                assert_eq!(word(bytes, 0x0c), 9);
                let addr = word(bytes, 0x10) as usize;
                let caps = [0x14, self.sink_rate, 0x84];
                let data = match addr {
                    0..=2 => &caps[addr..],
                    0x600 => &[1],
                    0x100 => &[0x14, 0x81],
                    0x202 => self.firmware_link.as_ref().unwrap().as_slice(),
                    _ => panic!("unexpected DPCD address {addr:#x}"),
                };
                assert_eq!(word(bytes, 0x24), (data.len() - 1) as u32);
                if core::mem::take(&mut self.defer_aux) {
                    put(bytes, 0x28, 2);
                    put(bytes, 0x2c, 5);
                } else {
                    let count = if core::mem::take(&mut self.short_aux) {
                        1
                    } else {
                        data.len()
                    };
                    bytes[0x14..0x14 + count].copy_from_slice(&data[..count]);
                    put(bytes, 0x24, count as u32);
                }
            }
            0x5070_0457 => {
                assert_eq!(object, DISPLAY);
                assert_eq!(word(bytes, 4), 2);
                match (bytes[8], bytes[9]) {
                    (1, 0) => assert_eq!(word(bytes, 0x0c), 0),
                    (0, 1) => assert_eq!(word(bytes, 0x0c), u32::MAX),
                    fields => panic!("unexpected SOR flush fields {fields:?}"),
                }
            }
            0x0073_1343 => {
                let attempts = self
                    .calls
                    .iter()
                    .filter(|call| **call == Call::Control(COMMON, command))
                    .count();
                let cmd = word(bytes, 8);
                assert!(
                    matches!(cmd, 0x83 | 0x4083),
                    "unexpected DP_CTRL cmd {cmd:#x} on attempt {attempts}"
                );
                assert_eq!(
                    word(bytes, 0x0c),
                    0x4_0004 | (u32::from(self.requested_rate) << 8)
                );
                if self.training_failures != 0 {
                    self.training_failures -= 1;
                    put(bytes, 0x10, 1 << 31);
                    return Ok(self.training_status);
                } else if let Some(rate) = self.negotiated_rate {
                    put(bytes, 0x0c, 0x0004 | (u32::from(rate) << 8));
                }
            }
            0x0073_0273 => assert_eq!(bytes[8], 1),
            0x0073_0293 => assert_eq!(word(bytes, 8), 7),
            0x0073_0295 => {
                assert_eq!(word(bytes, 8), 1);
                assert_eq!(word(bytes, 12), self.active_head);
            }
            _ => panic!("unexpected control {command:x}"),
        }
        Ok(0)
    }

    fn internal_control(&mut self, command: u32, bytes: &mut [u8]) -> Result<u32, BackendError> {
        self.calls.push(Call::Internal(command));
        assert_eq!(command, 0x2080_0a58);
        assert_eq!(bytes.len(), 56);
        let class = word(bytes, 0x1c);
        if class == 0xc57a {
            assert_eq!(word(bytes, 0x20), self.active_head);
            assert_eq!(word(bytes, 0), 0);
            assert_eq!(word(bytes, 0x24), 0);
            return Ok(0);
        }
        assert_eq!(word(bytes, 0), 1);
        assert!(matches!(class, 0xc57d | 0xc57e));
        let window = class == 0xc57e;
        if window {
            assert_eq!(
                word(bytes, 0x20),
                self.window_masks
                    .iter()
                    .position(|mask| mask & (1 << self.active_head) != 0)
                    .unwrap() as u32
            );
        }
        assert_eq!(word(bytes, 8), 0x100000 + u32::from(window) * 0x1000);
        assert_eq!(word(bytes, 0x10), 0xfff);
        assert_eq!(word(bytes, 0x18), 1);
        assert_eq!(word(bytes, 0x24), 1);
        assert_eq!(word(bytes, 0x28), 3);
        Ok(0)
    }

    fn allocate_memory(
        &mut self,
        session: RmSession,
        usage: MemoryUse,
        bytes: u64,
        alignment: u64,
    ) -> Result<DisplayMemory, BackendError> {
        assert_eq!(session, SESSION);
        assert_eq!(alignment, 4096);
        self.calls.push(Call::Memory(usage));
        let index = self.allocations;
        self.allocations += 1;
        let (base, aperture) = match usage {
            MemoryUse::Pushbuffer => {
                assert_eq!(bytes, 0x1000);
                (
                    0x100000 + u64::from(index) * 0x1000,
                    Aperture::CoherentSystem,
                )
            }
            MemoryUse::Scanout(layout) | MemoryUse::BootScanout(layout) => {
                let expected_pitch = self
                    .boot_layout
                    .map_or(7680, |boot| boot.pitch_bytes);
                let expected_bytes = (u64::from(expected_pitch) * 1080).next_multiple_of(4096);
                assert_eq!(bytes, expected_bytes);
                assert_eq!(
                    layout,
                    ScanoutLayout {
                        width: 1920,
                        height: 1080,
                        pitch_bytes: expected_pitch,
                    }
                );
                let base = if matches!(usage, MemoryUse::BootScanout(_)) {
                    0
                } else {
                    0x0200_0000 + u64::from(index - 2) * 0x0100_0000
                };
                (base, Aperture::Vram)
            }
        };
        Ok(DisplayMemory {
            range: DmaRange {
                base,
                bytes,
                aperture,
                contiguous: true,
            },
            context_dma: 0x0a00 + index,
        })
    }

    fn kickoff(&mut self, channel: DmaChannel, words: &[u32]) -> Result<u32, SubmitError> {
        self.calls.push(Call::Submit(channel.channel));
        assert_eq!(
            channel.rm_handle,
            if channel.channel == Channel::Core {
                0x104
            } else {
                0x105
            }
        );
        if let Some(error) = self.submit_error.take() {
            return Err(error);
        }
        if matches!(channel.channel, Channel::Window(_))
            && let Some(error) = self.window_submit_error.take()
        {
            return Err(error);
        }
        self.packets.push((channel.channel, words.to_vec()));
        Ok(core::mem::size_of_val(words) as u32)
    }

    fn active_raster(&mut self, head: u8) -> Option<ActiveRaster> {
        assert_eq!(u32::from(head), self.active_head);
        self.active_raster
    }

    fn boot_window_layout(
        &mut self,
        _: CoreRoute,
        _: ScanoutLayout,
    ) -> Result<Option<BootWindowLayout>, BackendError> {
        Ok(self.boot_layout)
    }

    fn confirm_boot_window(&mut self, _: Channel, context_dma: u32) -> Result<(), SubmitError> {
        assert!(self.boot_layout.is_some());
        self.confirmed_boot_context = Some(context_dma);
        Ok(())
    }

    fn wait_update(&mut self, channel: DmaChannel, put: u32) -> Result<(), SubmitError> {
        self.waits.push(channel.channel);
        let (_, words) = self
            .packets
            .iter()
            .rev()
            .find(|(kind, _)| *kind == channel.channel)
            .unwrap();
        assert_eq!(put, core::mem::size_of_val(words.as_slice()) as u32);
        Ok(())
    }

    fn delay_ms(&mut self, ms: u32) {
        self.calls.push(Call::Delay(ms));
    }
}

#[test]
fn stage2_lights_one_dp_head_at_240hz_and_flips_between_distinct_contexts() {
    let mut backend = Mock::new();
    backend.retry_connect = true;
    backend.defer_aux = true;
    backend.short_aux = true;
    backend.training_failures = 1;
    let mut stage = Stage2::new(SESSION);
    let active = stage.bring_up(&mut backend).unwrap();
    assert_eq!(active.timing.refresh_millihz(), Some(240_000));
    assert_eq!(
        active.dp_link,
        Some(DpLink {
            rate_code: 0x14,
            lanes: 4,
            enhanced_framing: true
        })
    );
    assert_eq!(active.edid.block(1), Some(&backend.edid[128..]));
    assert_eq!(active.front_buffer, 0);
    assert_eq!(active.pitch_bytes, 7680);
    assert_eq!(backend.memory.flushes, 4);
    assert_eq!(backend.packets[0], (Channel::Core, CORE_PACKET.to_vec()));
    assert!(
        backend.packets[1]
            .1
            .chunks_exact(2)
            .any(|pair| pair == [0x40240, 0xa02])
    );
    assert!(
        backend.packets[1]
            .1
            .chunks_exact(2)
            .any(|pair| pair == [0x40308, 0])
    );
    stage.flip(&mut backend, 1).unwrap();
    assert!(
        backend.packets[2]
            .1
            .chunks_exact(2)
            .any(|pair| pair == [0x40240, 0xa03])
    );
    assert!(
        backend.packets[2]
            .1
            .chunks_exact(2)
            .any(|pair| pair == [0x40308, 0])
    );
    assert_eq!(stage.active().unwrap().front_buffer, 1);
    assert_eq!(
        backend.waits,
        [
            Channel::Window(0),
            Channel::Core,
            Channel::Window(0),
        ]
    );

    use Call::*;
    let scanout = MemoryUse::Scanout(ScanoutLayout {
        width: 1920,
        height: 1080,
        pitch_bytes: 7680,
    });
    assert_eq!(
        backend.calls,
        [
            Alloc(2, 0x0073),
            Alloc(2, 0xc570),
            Alloc(3, 0xc371),
            Control(COMMON, 0x0073_0102),
            Control(COMMON, 0x0073_0107),
            Control(COMMON, 0x0073_0108),
            Delay(7),
            Control(COMMON, 0x0073_0108),
            Control(COMMON, 0x0073_0240),
            Control(COMMON, 0x0073_0250),
            Control(COMMON, 0x0073_0245),
            Control(COMMON, 0x0073_010c),
            Control(COMMON, 0x0073_02ad),
            Memory(MemoryUse::Pushbuffer),
            Internal(0x2080_0a58),
            Alloc(DISPLAY, 0xc57d),
            InstMem,
            InstMem,
            Flush,
            Memory(MemoryUse::Pushbuffer),
            Internal(0x2080_0a58),
            Alloc(DISPLAY, 0xc57e),
            InstMem,
            InstMem,
            Flush,
            Internal(0x2080_0a58),
            Alloc(DISPLAY, 0xc57a),
            Control(COMMON, 0x0073_1152),
            Control(COMMON, 0x0073_028b),
            Control(COMMON, 0x0073_1369),
            Control(COMMON, 0x0073_1341),
            Delay(5),
            Control(COMMON, 0x0073_1341),
            Control(COMMON, 0x0073_1341),
            Control(COMMON, 0x0073_1360),
            Control(DISPLAY, 0x5070_0457),
            Control(COMMON, 0x0073_1343),
            Control(COMMON, 0x0073_1343),
            Control(DISPLAY, 0x5070_0457),
            Memory(scanout),
            Memory(scanout),
            InstMem,
            InstMem,
            Flush,
            InstMem,
            InstMem,
            Flush,
            Control(COMMON, 0x0073_0295),
            Submit(Channel::Core),
            Submit(Channel::Window(0)),
            Submit(Channel::Window(0)),
        ]
    );
}

#[test]
fn stage2_keeps_the_boot_head_and_uses_its_valid_window() {
    let mut backend = Mock::new();
    backend.active_head = 2;
    backend.window_masks = [1, 2, 8, 4, 0, 0, 0, 0];
    let mut stage = Stage2::new(SESSION);
    let active = stage.bring_up(&mut backend).unwrap();
    assert_eq!(active.head, 2);
    assert_eq!(backend.packets[1].0, Channel::Window(3));
    let core = &backend.packets[0].1;
    assert!(
        core.chunks_exact(2)
            .any(|pair| { pair[0] & 0x3ff == 0x20 && pair[1] == 0x10 })
    );
    assert!(core.chunks_exact(2).any(|pair| {
        matches!(pair[0] & 0x3ff, 0x300 | 0x320 | 0x340 | 0x360) && pair[1] == 0x904
    }));
    assert!(
        core.chunks_exact(2)
            .any(|pair| { pair[0] & 0x3ff == 0x9c && pair[1] == 0xcf })
    );
}

#[test]
fn stage2_submits_scanout_without_dp_control_when_the_firmware_link_is_locked() {
    for (lane_status, reused) in [([0x07, 0, 1], true), ([0x01, 0, 1], false)] {
        let mut backend = Mock::new();
        backend.firmware_link = Some(lane_status);
        let mut stage = Stage2::new(SESSION);
        let active = stage.bring_up(&mut backend).unwrap();
        let link = active.dp_link.unwrap();
        assert_eq!(link.rate_code, 0x14);
        assert_eq!(link.lanes, if reused { 1 } else { 4 });
        assert_eq!(
            active.timing.refresh_millihz(),
            Some(if reused { 60_000 } else { 240_000 })
        );
        assert_eq!(
            backend.calls.contains(&Call::Control(DISPLAY, 0x5070_0457)),
            !reused
        );
        assert_eq!(
            backend.calls.contains(&Call::Control(COMMON, 0x0073_1343)),
            !reused
        );
        assert_eq!(
            backend
                .packets
                .iter()
                .map(|(channel, _)| *channel)
                .collect::<Vec<_>>(),
            [Channel::Core, Channel::Window(0)]
        );
    }
}

#[test]
fn stage2_keeps_an_active_dp_raster_when_its_timing_matches_edid() {
    for (width, refresh_millihz, preserve) in [
        (1920, 59_950, true),
        (1920, 75_000, false),
        (1280, 60_000, false),
    ] {
        let mut backend = Mock::new();
        backend.active_head = 2;
        backend.window_masks = [1, 2, 8, 4, 0, 0, 0, 0];
        backend.firmware_link = Some([0x07, 0, 1]);
        backend.active_raster = Some(ActiveRaster {
            width,
            height: 1080,
            refresh_millihz,
        });
        let mut stage = Stage2::new(SESSION);
        let active = stage.bring_up(&mut backend).unwrap();
        assert_eq!(active.timing.refresh_millihz(), Some(60_000));
        let core_packet = &backend.packets[0].1;
        if preserve {
            assert_eq!(
                core_packet.as_slice(),
                [
                    0x41180,
                    2,
                    0x41184,
                    0x0001_ffff,
                    0x41190,
                    0x0010_0780,
                    0x40200,
                    0
                ]
            );
        } else {
            assert_eq!(core_packet.len(), CORE_MODESET_WORDS);
        }
        assert_eq!(backend.packets[1].0, Channel::Window(3));
        assert_eq!(
            backend.calls.contains(&Call::Control(COMMON, 0x0073_0295)),
            !preserve
        );
    }
}

#[test]
fn stage2_exits_flush_mode_if_link_training_fails() {
    for (status, expected) in [
        (0, DisplayError::LinkTraining { errors: 1 << 31 }),
        (
            0xffff,
            DisplayError::Rm {
                command: 0x0073_1343,
                status: 0xffff,
            },
        ),
    ] {
        let mut backend = Mock::new();
        backend.sink_rate = 0x06;
        backend.requested_rate = 0x06;
        backend.training_failures = 2;
        backend.training_status = status;
        let mut stage = Stage2::new(SESSION);
        assert_eq!(stage.bring_up(&mut backend).unwrap_err(), expected);
        assert_eq!(
            backend.calls.last(),
            Some(&Call::Control(DISPLAY, 0x5070_0457))
        );
        assert!(backend.packets.is_empty());
        assert!(stage.needs_reset());
    }
}

#[test]
fn stage2_reselects_the_preferred_mode_for_limited_or_downtrained_dp() {
    for (sink_rate, requested_rate, negotiated_rate) in
        [(0x0a, 0x06, None), (0x1e, 0x14, Some(0x0a))]
    {
        let mut backend = Mock::new();
        backend.sink_rate = sink_rate;
        backend.requested_rate = requested_rate;
        backend.negotiated_rate = negotiated_rate;
        let mut stage = Stage2::new(SESSION);
        let active = stage.bring_up(&mut backend).unwrap();
        assert_eq!(active.timing.refresh_millihz(), Some(60_000));
        assert_eq!(
            active.dp_link.unwrap().rate_code,
            negotiated_rate.unwrap_or(requested_rate)
        );
    }
}

#[test]
fn stage2_uses_highest_1080p_refresh_when_edid_has_no_preferred_mode() {
    let mut backend = Mock::new();
    backend.sink_rate = 0x0a;
    backend.requested_rate = 0x0a;
    let base = &mut backend.edid[..128];
    base[19] = 3;
    base[24] &= !2;
    base[72..90].copy_from_slice(&DTD_240);
    base[72..74].copy_from_slice(&35_640u16.to_le_bytes());
    checksum_block(base);
    let cta = &mut backend.edid[128..];
    cta[3] = 0;
    checksum_block(cta);

    let mut stage = Stage2::new(SESSION);
    let active = stage.bring_up(&mut backend).unwrap();
    assert_eq!(active.timing.refresh_millihz(), Some(144_000));
}

#[test]
fn stage2_selects_hdmi_tmds_timing_with_or_without_scdc() {
    for (scdc, refresh) in [(false, 60_000), (true, 240_000)] {
        let mut backend = Mock::new();
        backend.hdmi = true;
        if scdc {
            let cta = &mut backend.edid[128..];
            cta.copy_within(7..25, 14);
            cta[2] = 14;
            cta[7..14].copy_from_slice(&[0x66, 0xd8, 0x5d, 0xc4, 1, 120, 0x88]);
            checksum_block(cta);
        } else {
            // EDID 1.3 HDMI monitor advertising 1080p60 only as a native VIC.
            let base = &mut backend.edid[..128];
            base[19] = 3;
            base[54..72].fill(0);
            checksum_block(base);
            let cta = &mut backend.edid[128..];
            cta[5] |= 0x80;
            checksum_block(cta);
        }
        let mut stage = Stage2::new(SESSION);
        let active = stage.bring_up(&mut backend).unwrap();
        assert_eq!(active.timing.refresh_millihz(), Some(refresh));
        assert_eq!(active.protocol, OutputProtocol::SingleTmdsB);
        assert!(active.dp_link.is_none());
        assert!(
            backend
                .calls
                .contains(&Call::Control(COMMON, SetHdmiEnable::COMMAND))
        );
        assert_eq!(
            backend
                .calls
                .contains(&Call::Control(COMMON, SetHdmiSinkCaps::COMMAND)),
            scdc
        );
        assert!(
            !backend
                .calls
                .contains(&Call::Control(COMMON, DpAux::COMMAND))
        );
        assert!(
            backend.packets[0]
                .1
                .chunks_exact(2)
                .any(|pair| pair == [0x42020, 0x10])
        );
    }
}

#[test]
fn stage2_reuses_rm_objects_during_probe_retry_and_tracks_flip_commit() {
    let mut backend = Mock::new();
    backend.connected = false;
    let mut stage = Stage2::new(SESSION);
    assert_eq!(
        stage.bring_up(&mut backend).unwrap_err(),
        DisplayError::NoConnectedOutput
    );
    assert!(!stage.needs_reset());
    backend.connected = true;
    stage.bring_up(&mut backend).unwrap();
    assert_eq!(
        backend
            .calls
            .iter()
            .filter(|call| **call == Call::Alloc(2, 0x0073))
            .count(),
        1
    );

    let before_put = SubmitError::BeforePut(BackendError(1));
    backend.submit_error = Some(before_put);
    assert_eq!(
        stage.flip(&mut backend, 1),
        Err(DisplayError::Submit {
            channel: Channel::Window(0),
            error: before_put
        })
    );
    assert_eq!(stage.active().unwrap().front_buffer, 0);
    stage.flip(&mut backend, 1).unwrap();
    assert_eq!(stage.active().unwrap().front_buffer, 1);

    let unknown = SubmitError::CompletionUnknown(BackendError(2));
    backend.submit_error = Some(unknown);
    assert_eq!(
        stage.flip(&mut backend, 0),
        Err(DisplayError::Submit {
            channel: Channel::Window(0),
            error: unknown
        })
    );
    assert_eq!(stage.flip(&mut backend, 0), Err(DisplayError::NeedsReset));
    assert!(stage.active().is_none());
}

#[test]
fn stage2_requests_boot_scanout_for_front_buffer_when_reusing_armed_window() {
    let mut backend = Mock::new();
    backend.firmware_link = Some([0x07, 0, 1]);
    backend.active_raster = Some(ActiveRaster {
        width: 1920,
        height: 1080,
        refresh_millihz: 60_000,
    });
    backend.boot_layout = Some(BootWindowLayout {
        pitch_bytes: 8192,
        format: PixelFormat::A8R8G8B8,
    });
    let mut stage = Stage2::new(SESSION);
    let active = stage.bring_up(&mut backend).unwrap();
    assert_eq!(active.pitch_bytes, 8192);
    assert_eq!(active.front_buffer, 0);
    assert_eq!(active.buffers[0].range.base, 0);
    assert_ne!(active.buffers[1].range.base, 0);
    assert_eq!(
        backend.confirmed_boot_context,
        Some(active.buffers[0].context_dma)
    );
    let boot_layout = ScanoutLayout {
        width: 1920,
        height: 1080,
        pitch_bytes: 8192,
    };
    assert!(
        backend
            .calls
            .contains(&Call::Memory(MemoryUse::BootScanout(boot_layout)))
    );
    assert!(
        backend
            .calls
            .contains(&Call::Memory(MemoryUse::Scanout(boot_layout)))
    );
    assert!(backend.packets.iter().all(|(ch, _)| *ch != Channel::Core));
}

#[test]
fn stage2_set_mode_enumerates_link_fitting_modes_and_switches_without_dp_retrain() {
    let mut backend = Mock::new();
    // Start on a 1-lane HBR2 firmware link at 1080p60 (180 MHz limit).
    backend.firmware_link = Some([0x07, 0, 1]);
    backend.active_raster = Some(ActiveRaster {
        width: 1920,
        height: 1080,
        refresh_millihz: 60_000,
    });
    backend.boot_layout = Some(BootWindowLayout {
        pitch_bytes: 8192,
        format: PixelFormat::A8R8G8B8,
    });
    let mut stage = Stage2::new(SESSION);
    let active = stage.bring_up(&mut backend).unwrap();
    assert_eq!(active.timing.refresh_millihz(), Some(60_000));
    let modes = active.available_modes(64 << 20);
    assert!(modes.iter().any(|t| t.refresh_millihz() == Some(60_000)));
    assert!(modes.iter().all(|t| t.pixel_clock_hz <= 180_000_000));
    assert!(!modes.iter().any(|t| (239_500..=240_500).contains(&t.refresh_millihz().unwrap_or(0))));

    // Requesting 240 Hz above the trained 1-lane HBR2 link must fail cleanly without DP_CTRL or SOR flush.
    assert!(matches!(
        stage.set_mode(&mut backend, 1920, 1080, 240_000),
        Err(DisplayError::ModeUnavailable | DisplayError::InsufficientLinkBandwidth)
    ));
    assert!(!backend.calls.contains(&Call::Control(COMMON, DpControl::COMMAND)));

    // On a 4-lane HBR2 link (trained during bring-up), switching from 240 Hz to 60 Hz
    // fits the live link and emits a full C57D Core + Window modeset without DP retraining.
    let mut backend_4lane = Mock::new();
    let mut stage_4lane = Stage2::new(SESSION);
    let active_4lane = stage_4lane.bring_up(&mut backend_4lane).unwrap();
    assert!((239_500..=240_500).contains(&active_4lane.timing.refresh_millihz().unwrap()));
    backend_4lane.calls.clear();
    backend_4lane.packets.clear();
    let updated = stage_4lane.set_mode(&mut backend_4lane, 1920, 1080, 60_000).unwrap();
    assert_eq!(updated.timing.refresh_millihz(), Some(60_000));
    assert!(!backend_4lane.calls.contains(&Call::Control(COMMON, DpControl::COMMAND)));
    assert!(backend_4lane.packets.iter().any(|(ch, words)| *ch == Channel::Core && words.len() == CORE_MODESET_WORDS));
}

#[test]
fn stage2_resolution_changes_preserve_both_buffers_pitch_and_mode_order() {
    let mut backend = Mock::new();
    // Add CTA 720p60 alongside the existing 1080p timings.
    let cta = &mut backend.edid[128..];
    cta.copy_within(7..25, 8);
    cta[2] = 8;
    cta[4] = 0x43;
    cta[7] = 4;
    checksum_block(cta);
    let mut stage = Stage2::new(SESSION);
    let active = stage.bring_up(&mut backend).unwrap();
    let original_buffers = active.buffers;
    let original_pitch = active.pitch_bytes;
    let original_modes = active.available_modes(64 << 20);
    backend.calls.clear();

    for (width, height) in [(1280, 720), (1920, 1080), (1280, 720)] {
        let active = stage.set_mode(&mut backend, width, height, 60_000).unwrap();
        assert_eq!(active.pitch_bytes, original_pitch);
        assert_eq!(active.buffers, original_buffers);
        assert_eq!(active.available_modes(64 << 20), original_modes);
        // Both flips remain bounded by their original ContextDMA descriptors.
        stage.flip(&mut backend, 1).unwrap();
        stage.flip(&mut backend, 0).unwrap();
    }
    assert!(!backend.calls.iter().any(|call| matches!(call, Call::Memory(_) | Call::InstMem)));
}

#[test]
fn stage2_rejects_edid_modes_that_exceed_established_scanout_before_put() {
    let mut backend = Mock::new();
    // Advertise 3840x2160 at 594 MHz in the base DTD. CTA still supplies the
    // initial 1080p240 mode, and the trained 4-lane link fits both clocks.
    backend.edid[54 + 2] = 0;
    backend.edid[54 + 4] = 0xf1;
    backend.edid[54 + 5] = 0x70;
    backend.edid[54 + 7] = 0x80;
    backend.edid[54..56].copy_from_slice(&59400u16.to_le_bytes());
    checksum_block(&mut backend.edid[..128]);
    let mut stage = Stage2::new(SESSION);
    let active = stage.bring_up(&mut backend).unwrap();
    let oversized = active.edid.modes.iter().find(|mode| mode.timing.horizontal.active == 3840).unwrap();
    let refresh = oversized.timing.refresh_millihz().unwrap() as u32;
    assert!(active.available_modes(64 << 20).iter().all(|timing| timing.horizontal.active != 3840));
    assert!(active.available_modes(4096).is_empty());
    let original_timing = active.timing;
    backend.calls.clear();
    backend.packets.clear();
    assert_eq!(stage.set_mode(&mut backend, 3840, 2160, refresh).unwrap_err(), DisplayError::ModeUnavailable);
    assert_eq!(stage.active().unwrap().timing, original_timing);
    assert!(backend.calls.is_empty());
    assert!(backend.packets.is_empty());
}

#[test]
fn stage2_modeset_requires_reset_after_core_put_if_window_cannot_submit() {
    for core_published in [false, true] {
        let mut backend = Mock::new();
        let mut stage = Stage2::new(SESSION);
        let original_timing = stage.bring_up(&mut backend).unwrap().timing;
        backend.calls.clear();
        backend.packets.clear();
        let error = BackendError(0x40);
        if core_published {
            backend.window_submit_error = Some(SubmitError::BeforePut(error));
        } else {
            backend.submit_error = Some(SubmitError::BeforePut(error));
        }
        assert_eq!(
            stage.set_mode(&mut backend, 1920, 1080, 60_000).unwrap_err(),
            DisplayError::Submit {
                channel: if core_published { Channel::Window(0) } else { Channel::Core },
                error: if core_published { SubmitError::CompletionUnknown(error) } else { SubmitError::BeforePut(error) },
            }
        );
        if core_published {
            assert!(stage.active().is_none());
            let calls = backend.calls.len();
            assert_eq!(stage.set_mode(&mut backend, 1920, 1080, 60_000).unwrap_err(), DisplayError::NeedsReset);
            assert_eq!(backend.calls.len(), calls);
        } else {
            assert_eq!(stage.active().unwrap().timing, original_timing);
            stage.set_mode(&mut backend, 1920, 1080, 60_000).unwrap();
        }
    }
}
