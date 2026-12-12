//! Turing Core and Window DMA methods and CursorImm PIO writes.

use crate::edid::{AxisTiming, Timing};

// core/nv-core/src/gpu/display.rs (TU10x) and display_channels.rs
// (nvdisp_v0300_channel_num / nvdisp_v0300_channel_user_area).
pub const NVC57D: u32 = 0xc57d;
pub const NVC57E: u32 = 0xc57e;
pub const NVC57A: u32 = 0xc57a;
pub const CORE_BAR0: u32 = 0x680000;
pub const WINDOW0_BAR0: u32 = 0x690000;
pub const CURSOR0_BAR0: u32 = 0x6d8000;
pub const RING_BYTES: u32 = 0x1000;
pub const RING_PUT_LIMIT: u32 = 0x0fd0;
pub const RING_JUMP_TO_START: u32 = 0x2000_0000;
pub const HEAD_COUNT: u8 = 4;
pub const WINDOW_COUNT: u8 = 8;
pub const SOR_COUNT: u8 = 4;

pub const CORE_MODESET_WORDS: usize = 44;
pub const WINDOW_FLIP_WORDS: usize = 58;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EncodeError {
    BufferTooSmall,
    InvalidRouting,
    UnsupportedTiming,
    InvalidSurface,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum OutputProtocol {
    SingleTmdsA = 1,
    SingleTmdsB = 2,
    DualTmds = 5,
    DpA = 8,
    DpB = 9,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CoreRoute {
    pub head: u8,
    pub window: u8,
    pub sor: u8,
    pub display_id: u32,
    pub protocol: OutputProtocol,
}

/// Includes window ownership, SOR routing, viewport, timing, and Core UPDATE.
///
/// Method order and defaults follow nvidia_rs_modeset.c:2884–3018 on C5.
/// NVIDIA open-gpu-doc clc57d.h defines the per-head, window, and SOR banks.
pub fn encode_core_modeset<'a>(
    timing: &Timing,
    route: CoreRoute,
    out: &'a mut [u32],
) -> Result<&'a [u32], EncodeError> {
    if route.head >= HEAD_COUNT
        || route.window >= WINDOW_COUNT
        || route.sor >= SOR_COUNT
        || !route.display_id.is_power_of_two()
    {
        return Err(EncodeError::InvalidRouting);
    }
    let polarity = timing.polarity.ok_or(EncodeError::UnsupportedTiming)?;
    if !supports_timing(*timing) {
        return Err(EncodeError::UnsupportedTiming);
    }
    let h = RasterAxis::from_timing(timing.horizontal)?;
    let v = RasterAxis::from_timing(timing.vertical)?;
    let viewport = xy(timing.horizontal.active, timing.vertical.active);
    let hz = timing.pixel_clock_hz as u32;
    let head = 0x2000 + u32::from(route.head) * 0x400;
    let sor = 0x0300 + u32::from(route.sor) * 0x20;
    let win = 0x1000 + u32::from(route.window) * 0x80;
    // The C5 low fields follow reference/nvdriver/kernel-open/nvidia-modeset/
    // nvidia_rs_modeset.c:2941-3018. Direct TU106 evidence in
    // docs/M4D-DISPLAY-WIRE.md:138-152 shows EXT_PACKET_WIN=NONE is required
    // here: 0xfc000000 | the reference low fields. 0x41 alone was rejected.
    let output_resource = 0xfc00_0041
        | (u32::from(!polarity.positive_hsync) << 2)
        | (u32::from(!polarity.positive_vsync) << 3);
    // R580 clc57d.h: declare two output scaler taps (bit 12) matching OUTPUT_SCALER=0x11.
    // Verified accepted on TU106 (docs/M4D-DISPLAY-WIRE.md:117-154); 0x4 alone caused Xid 56.
    let head_usage_bounds = (1 << 12) | 4;

    let [owner, formats, usage] = window_binding(win, route.head, timing.horizontal.active);
    let methods = [
        (sor, (route.protocol as u32) << 8 | (1 << route.head)), // SOR_SET_CONTROL
        owner,
        formats,
        usage,
        (head + 0x020, route.display_id),           // DISPLAY_ID(0)
        (head + 0x004, output_resource),            // CONTROL_OUTPUT_RESOURCE
        (head + 0x008, 0),                          // CONTROL
        (head + 0x064, xy(h.total, v.total)),       // RASTER_SIZE
        (head + 0x068, xy(h.sync_end, v.sync_end)), // RASTER_SYNC_END
        (head + 0x06c, xy(h.blank_end, v.blank_end)), // RASTER_BLANK_END
        (head + 0x070, xy(h.blank_start, v.blank_start)), // RASTER_BLANK_START
        (head + 0x00c, hz),                         // PIXEL_CLOCK_FREQUENCY
        (head + 0x01c, 0),                          // PIXEL_CLOCK_CONFIGURATION
        (head + 0x028, hz),                         // PIXEL_CLOCK_FREQUENCY_MAX
        (head + 0x030, head_usage_bounds),          // HEAD_USAGE_BOUNDS
        (head + 0x014, 0x11),                       // OUTPUT_SCALER
        (head + 0x048, 0),                          // VIEWPORT_POINT_IN
        (head + 0x04c, viewport),                   // VIEWPORT_SIZE_IN
        (head + 0x058, viewport),                   // VIEWPORT_SIZE_OUT
        (head + 0x05c, 0),                          // VIEWPORT_POINT_OUT_ADJUST
        // TU106 rejected FORMAT=0 with ENABLE clear (Xid 56 at 0x209c).
        (head + 0x09c, PixelFormat::A8R8G8B8 as u32),
        (0x0200, 0), // UPDATE
    ];
    encode_methods(&methods, out)
}

/// Binds the primary window while retaining the active head and output mode.
pub(crate) fn encode_core_window_binding(
    timing: Timing,
    head: u8,
    window: u8,
    out: &mut [u32],
) -> Result<&[u32], EncodeError> {
    if head >= HEAD_COUNT || window >= WINDOW_COUNT {
        return Err(EncodeError::InvalidRouting);
    }
    if !supports_timing(timing) {
        return Err(EncodeError::UnsupportedTiming);
    }
    let win = 0x1000 + u32::from(window) * 0x80;
    let [owner, formats, usage] = window_binding(win, head, timing.horizontal.active);
    encode_methods(&[owner, formats, usage, (0x0200, 0)], out)
}

fn window_binding(win: u32, head: u8, width: u32) -> [(u32, u32); 3] {
    // R580 clc57d.h: format bits 0..16 (0x0001_ffff; bit 17 rejected by TU106 with
    // Xid 56 at 0x1004), input scaler TAPS_2 at bit 20, and max pixels fetched per
    // line in bits 14:0 (0x0012_0000 rejected by TU106 with Xid 56 at 0x1010).
    // Verified accepted on TU106 (docs/M4D-DISPLAY-WIRE.md:117-154).
    [
        (win, u32::from(head)),
        (win + 0x04, 0x0001_ffff),
        (win + 0x10, (1 << 20) | (width & 0x7fff)),
    ]
}

pub(crate) fn supports_timing(timing: Timing) -> bool {
    // C57D raster fields are 15 bits. This path presents unscaled RGB888.
    !timing.interlaced
        && !timing.ycbcr420_only
        && timing.polarity.is_some()
        && (1..=0x7fff_ffff).contains(&timing.pixel_clock_hz)
        && RasterAxis::from_timing(timing.horizontal).is_ok()
        && RasterAxis::from_timing(timing.vertical).is_ok()
}

struct RasterAxis {
    total: u32,
    sync_end: u32,
    blank_end: u32,
    blank_start: u32,
}

impl RasterAxis {
    fn from_timing(axis: AxisTiming) -> Result<Self, EncodeError> {
        if axis.active == 0 || axis.sync_width == 0 || axis.total() > 0x7fff {
            return Err(EncodeError::UnsupportedTiming);
        }
        // The hardware raster starts at sync. END and START are inclusive.
        let blank_end = axis.sync_width + axis.back_porch - 1;
        Ok(Self {
            total: axis.total() as u32,
            sync_end: axis.sync_width - 1,
            blank_end,
            blank_start: blank_end + axis.active,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum PixelFormat {
    A8R8G8B8 = 0xcf,
    X8R8G8B8 = 0xe6,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowSurface {
    pub width: u16,
    pub height: u16,
    pub pitch_bytes: u32,
    pub format: PixelFormat,
    pub context_dma: u32,
    /// Byte offset relative to the ISO ContextDMA base.
    pub offset_bytes: u64,
}

pub fn minimum_pitch(width: u16) -> u32 {
    (u32::from(width) * 4).next_multiple_of(64)
}

/// Unscaled plane 0 flip with a pitch-linear RGB surface.
///
/// nvidia_rs_modeset.c:2700–2745,3041–3105 and NVIDIA open-gpu-doc clc57e.h.
pub fn encode_window_flip<'a>(
    surface: &WindowSurface,
    out: &'a mut [u32],
) -> Result<&'a [u32], EncodeError> {
    let pitch_units = surface.pitch_bytes >> 6;
    let offset_units = surface.offset_bytes >> 8;
    if surface.width == 0
        || surface.height == 0
        || surface.context_dma == 0
        || surface.pitch_bytes & 63 != 0
        || surface.pitch_bytes < minimum_pitch(surface.width)
        || pitch_units > 0x1fff
        || surface.offset_bytes & 0xff != 0
        || offset_units > u64::from(u32::MAX)
    {
        return Err(EncodeError::InvalidSurface);
    }
    // R580 clc57e.h and nvkms-evo3.c (EvoFlipC3Common, EvoFlipC5Common,
    // UpdateWindowC3): UPDATE validates and commits ASSEMBLY, which resets
    // after channel allocation. Emit the full pitch-linear RGB surface layout,
    // Turing identity FMT matrix (nvkms-evo3.c:110,4637), composition bypass,
    // cleared interlocks (0x370/0x374), and UPDATE with RELEASE_ELV_TRUE (bit 0).
    let size = xy(u32::from(surface.width), u32::from(surface.height));
    let methods = [
        (0x0224, size),                  // SET_SIZE
        (0x0228, 0x10),                  // SET_STORAGE (PITCH)
        (0x022c, surface.format as u32), // SET_PARAMS
        (0x0230, pitch_units),           // SET_PLANAR_STORAGE(0)
        (0x0240, surface.context_dma),   // SET_CONTEXT_DMA_ISO(0)
        (0x0260, offset_units as u32),   // SET_OFFSET(0)
        (0x0290, 0),                     // SET_POINT_IN(0)
        (0x0298, size),                  // SET_SIZE_IN
        (0x02a4, size),                  // SET_SIZE_OUT
        (0x02a8, 0x11),                  // SET_CONTROL_INPUT_SCALER (TAPS_2 V/H)
        (0x02ec, 0x0001_0000),           // SET_COMPOSITION_CONTROL (BYPASS_ENABLE)
        (0x0308, 0),                     // SET_PRESENT_CONTROL (non-tearing)
        (0x0400, 0x0001_0000),           // SET_FMT_COEFFICIENT_C00 (identity)
        (0x0404, 0),                     // SET_FMT_COEFFICIENT_C01
        (0x0408, 0),                     // SET_FMT_COEFFICIENT_C02
        (0x040c, 0),                     // SET_FMT_COEFFICIENT_C03
        (0x0410, 0),                     // SET_FMT_COEFFICIENT_C10
        (0x0414, 0x0001_0000),           // SET_FMT_COEFFICIENT_C11 (identity)
        (0x0418, 0),                     // SET_FMT_COEFFICIENT_C12
        (0x041c, 0),                     // SET_FMT_COEFFICIENT_C13
        (0x0420, 0),                     // SET_FMT_COEFFICIENT_C20
        (0x0424, 0),                     // SET_FMT_COEFFICIENT_C21
        (0x0428, 0x0001_0000),           // SET_FMT_COEFFICIENT_C22 (identity)
        (0x042c, 0),                     // SET_FMT_COEFFICIENT_C23
        (0x0444, 0),                     // SET_CONTEXT_DMA_ILUT (disabled)
        (0x0528, 0),                     // SET_CONTEXT_DMA_TMO_LUT (disabled)
        (0x0370, 0),                     // SET_INTERLOCK_FLAGS (none)
        (0x0374, 0),                     // SET_WINDOW_INTERLOCK_FLAGS (none)
        (0x0200, 1),                     // UPDATE (RELEASE_ELV_TRUE)
    ];
    encode_methods(&methods, out)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MmioWrite {
    pub offset: u32,
    pub value: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CursorMove {
    pub free_register: u32,
    pub writes: [MmioWrite; 2],
}

impl CursorMove {
    pub fn is_ready(free_register: u32) -> bool {
        free_register != u32::MAX && free_register & 0x3f >= 2
    }
}

/// nvidia_rs_modeset.c:3111–3118,4986–4997 and NVIDIA open-gpu-doc clc57a.h.
pub fn encode_cursor_move(head: u8, x: i16, y: i16) -> Result<CursorMove, EncodeError> {
    if head >= HEAD_COUNT {
        return Err(EncodeError::InvalidRouting);
    }
    let base = CURSOR0_BAR0 + u32::from(head) * 0x1000;
    Ok(CursorMove {
        free_register: base + 0x008,
        writes: [
            MmioWrite {
                offset: base + 0x208,
                value: xy(u32::from(x as u16), u32::from(y as u16)),
            },
            MmioWrite {
                offset: base + 0x200,
                value: 0,
            },
        ],
    })
}

fn xy(x: u32, y: u32) -> u32 {
    y << 16 | x
}

fn encode_methods<'a>(
    methods: &[(u32, u32)],
    out: &'a mut [u32],
) -> Result<&'a [u32], EncodeError> {
    let words = out
        .get_mut(..methods.len() * 2)
        .ok_or(EncodeError::BufferTooSmall)?;
    // core/nv-core/src/gpu/nvdisp_pushbuf.rs:79–86 and nvidia_rs_modeset.c:2318–2333.
    for (pair, &(offset, data)) in words.as_chunks_mut::<2>().0.iter_mut().zip(methods) {
        *pair = [(1 << 18) | offset, data];
    }
    Ok(words)
}
