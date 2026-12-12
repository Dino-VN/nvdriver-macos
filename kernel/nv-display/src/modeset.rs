//! Single-head TU106 DisplayPort and HDMI bring-up and page flips.

use crate::edid::{Edid, EdidError, Timing};
use crate::instmem::{
    Aperture, BindError, BindingKey, ContextDma, DescriptorError, DmaRange, InstMem, InstMemIo,
};
use crate::pushbuf::{
    self, CORE_MODESET_WORDS, CoreRoute, EncodeError, OutputProtocol, PixelFormat,
    WINDOW_FLIP_WORDS, WindowSurface,
};
use crate::rm_ctrl::{
    self, DfpAssignSor, DpAux, DpControl, DpGetCaps, DpGetLinkConfig, GetActiveDisplay,
    GetConnectState, GetConnectorData, GetEdid, GetHeadWindowAssignment, GetNumHeads, GetOrInfo,
    GetSupportedDisplays, GetType, RmControl, SetHdmiEnable, SetHdmiSinkCaps, SetMonitorPower,
    SetSorFlushMode,
};

// core/nv-core/src/gpu/display.rs (TU10x). One active head and window.
pub const NV04_DISPLAY_COMMON: u32 = 0x0073;
pub const NVC570_DISPLAY: u32 = 0xc570;
pub const NVC371_DISP_SF_USER: u32 = 0xc371;

// NVIDIA open-gpu-doc tu102/dev_display_withoffset.ref.txt:1228–1239,2901–2910
// and reference/nvdriver/src/nvidia/kernel/ga10x_events.rs:941–969.
pub const VBLANK_STATUS_W1C: u32 = 0x611800;
pub const VBLANK_LAST_DATA: u32 = 2;

const NV_ERR_NOT_READY: u32 = 0x55;
const PROBE_ATTEMPTS: usize = 5;
const DISPLAY_TYPE_DFP: u32 = 2;
const OUTPUT_RESOURCE_SOR: u32 = 2;

// R580.178.04 ctrl0073dp.h: NV0073_CTRL_DP_CMD_*.
const DP_SET_LANES_AND_RATE: u32 = (1 << 0) | (1 << 1);
const DP_SET_ENHANCED_FRAMING: u32 = 1 << 7;
const DP_FALLBACK_CONFIG: u32 = 1 << 14;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RmSession {
    pub client: u32,
    pub device: u32,
    pub subdevice: u32,
    pub subdevice_instance: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemoryUse {
    Pushbuffer,
    Scanout(ScanoutLayout),
    /// Front scanout buffer adopting the live boot framebuffer surface without
    /// overwriting its contents.
    BootScanout(ScanoutLayout),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScanoutLayout {
    pub width: u32,
    pub height: u32,
    pub pitch_bytes: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DisplayMemory {
    pub range: DmaRange,
    pub context_dma: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Channel {
    Core,
    Window(u8),
}

impl Channel {
    pub const fn class(self) -> u32 {
        match self {
            Self::Core => pushbuf::NVC57D,
            Self::Window(_) => pushbuf::NVC57E,
        }
    }

    pub const fn bar0_offset(self) -> u32 {
        match self {
            Self::Core => pushbuf::CORE_BAR0,
            Self::Window(index) => pushbuf::WINDOW0_BAR0 + index as u32 * 0x1000,
        }
    }

    pub const fn number(self) -> u8 {
        match self {
            Self::Core => 0,
            Self::Window(index) => index + 1,
        }
    }

    pub const fn instance(self) -> u8 {
        match self {
            Self::Core => 0,
            Self::Window(index) => index,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DmaChannel {
    pub channel: Channel,
    pub head: u8,
    pub rm_handle: u32,
    pub ring: DisplayMemory,
}

/// Backend-specific failure code. RM completion status is returned separately.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BackendError(pub u32);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubmitError {
    /// No packet was published to the display engine.
    BeforePut(BackendError),
    /// Publication or completion could not be confirmed.
    CompletionUnknown(BackendError),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ActiveRaster {
    pub width: u32,
    pub height: u32,
    pub refresh_millihz: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BootWindowLayout {
    pub pitch_bytes: u32,
    pub format: PixelFormat,
}

/// Transport and ownership for an RM display session on an initialized GPU.
///
/// Calls are serialized with other display writers. Instance memory is a
/// registered, zeroed 64 KiB VRAM block dedicated to this driver. The backend
/// owns all allocations and retains them until it can quiesce their users.
pub trait DisplayBackend: InstMemIo<Error = BackendError> {
    fn rm_alloc(
        &mut self,
        client: u32,
        parent: u32,
        class: u32,
        params: &mut [u8],
    ) -> Result<u32, BackendError>;

    /// Returns an RM completion status and copies back the in-place payload,
    /// including on a retry status. Transport failures return BackendError.
    fn rm_control(
        &mut self,
        client: u32,
        object: u32,
        command: u32,
        params: &mut [u8],
    ) -> Result<u32, BackendError>;

    /// Submits a GSP control using the GPU's internal RM client and subdevice.
    fn internal_control(&mut self, command: u32, params: &mut [u8]) -> Result<u32, BackendError>;

    /// Measures the active raster of a running head.
    fn active_raster(&mut self, head: u8) -> Option<ActiveRaster>;

    /// Returns the armed surface layout if the Window owns compatible boot
    /// scanout. A live Window with an incompatible layout fails before PUT.
    fn boot_window_layout(
        &mut self,
        route: CoreRoute,
        layout: ScanoutLayout,
    ) -> Result<Option<BootWindowLayout>, BackendError>;

    /// Confirms that the Window switched to the submitted surface.
    fn confirm_boot_window(
        &mut self,
        channel: Channel,
        context_dma: u32,
    ) -> Result<(), SubmitError>;

    /// Registers an NV01_CONTEXT_DMA handle in the backend's RM bookkeeping.
    /// Pushbuffers use coherent DMA with a zeroed 4 KiB ring. Scanout memory
    /// uses pitch-linear VRAM or coherent system memory. Initialize scanout
    /// contents before returning. The context covers range.base
    /// through range.base + range.bytes - 1.
    fn allocate_memory(
        &mut self,
        session: RmSession,
        usage: MemoryUse,
        bytes: u64,
        alignment: u64,
    ) -> Result<DisplayMemory, BackendError>;

    /// Publishes the batch via the channel ring and returns the submitted PUT.
    fn kickoff(&mut self, channel: DmaChannel, words: &[u32]) -> Result<u32, SubmitError>;

    /// Waits for the submitted update. For Window this includes presentation
    /// and release of the previous scanout buffer.
    fn wait_update(&mut self, channel: DmaChannel, put: u32) -> Result<(), SubmitError>;

    fn delay_ms(&mut self, milliseconds: u32);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DisplayError {
    Allocation {
        class: u32,
        error: BackendError,
    },
    Control {
        command: u32,
        error: BackendError,
    },
    Memory {
        usage: MemoryUse,
        error: BackendError,
    },
    Rm {
        command: u32,
        status: u32,
    },
    InvalidReply {
        command: u32,
    },
    Edid(EdidError),
    Dma(DescriptorError),
    InstMem(BindError<BackendError>),
    Encode(EncodeError),
    Submit {
        channel: Channel,
        error: SubmitError,
    },
    InvalidSession,
    InvalidMemory,
    NoConnectedOutput,
    ModeUnavailable,
    NoSorAssignment,
    NoWindowAssignment,
    UnsupportedOutputResource,
    InsufficientLinkBandwidth,
    LinkTraining {
        errors: u32,
    },
    AuxReply {
        reply_type: u32,
    },
    AlreadyActive,
    NotActive,
    InvalidBuffer,
    NeedsReset,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DpLink {
    /// DPCD bandwidth code in 270 Mbit/s steps.
    pub rate_code: u8,
    pub lanes: u8,
    pub enhanced_framing: bool,
}

impl DpLink {
    fn rgb8_clock_limit(self) -> u64 {
        // 8b/10b payload: 270 Mbit/s × 8/10 per rate-code unit.
        let payload = u64::from(self.rate_code) * 216_000_000 * u64::from(self.lanes);
        payload / 24
    }

    fn fits_rgb8(self, pixel_clock_hz: u64) -> bool {
        pixel_clock_hz <= self.rgb8_clock_limit()
    }

    fn control_data(self) -> u32 {
        // R580.178.04 ctrl0073dp.h: NV0073_CTRL_DP_DATA_SET_*.
        u32::from(self.lanes)
            | (u32::from(self.rate_code) << 8)
            | (u32::from(self.enhanced_framing) << 18)
    }

    fn within(self, maximum: Self) -> bool {
        matches!(self.rate_code, 0x06 | 0x0a | 0x14 | 0x1e)
            && self.rate_code <= maximum.rate_code
            && matches!(self.lanes, 1 | 2 | 4)
            && self.lanes <= maximum.lanes
            && (!self.enhanced_framing || maximum.enhanced_framing)
    }
}

#[derive(Debug)]
pub struct ActiveDisplay {
    pub display_id: u32,
    pub head: u8,
    pub sor: u8,
    pub timing: Timing,
    pub edid: Edid,
    pub protocol: OutputProtocol,
    pub dp_link: Option<DpLink>,
    pub pitch_bytes: u32,
    pub buffers: [DisplayMemory; 2],
    pub front_buffer: usize,
    core: DmaChannel,
    window: DmaChannel,
    hdmi: bool,
    reuse_window: bool,
    format: PixelFormat,
}

impl ActiveDisplay {
    fn surface(&self, index: usize) -> WindowSurface {
        WindowSurface {
            width: self.timing.horizontal.active as u16,
            height: self.timing.vertical.active as u16,
            pitch_bytes: self.pitch_bytes,
            format: self.format,
            context_dma: self.buffers[index].context_dma,
            offset_bytes: 0,
        }
    }

    fn max_clock_hz(&self) -> u64 {
        match self.protocol {
            // Stay within the verified active DP link bandwidth until R580
            // DP_CTRL (0x731343) link retraining succeeds on TU106; retraining
            // currently fails with 0xffff after SetSorFlushMode and drops signal.
            OutputProtocol::DpA | OutputProtocol::DpB => {
                self.dp_link.map_or(0, DpLink::rgb8_clock_limit)
            }
            _ => {
                if self.hdmi || self.protocol == OutputProtocol::DualTmds {
                    self.edid.hdmi.tmds_limit()
                } else {
                    self.edid.hdmi.tmds_limit().min(165_000_000)
                }
            }
        }
    }

    /// Returns deduplicated progressive EDID timings that fit the live link,
    /// both established scanout buffers, and `max_scanout_bytes` aperture.
    pub fn available_modes(&self, max_scanout_bytes: u64) -> alloc::vec::Vec<Timing> {
        let max_clock = self.max_clock_hz();
        let mut out = alloc::vec::Vec::new();
        let mut push_unique = |timing: Timing| {
            let Some(refresh) = timing.refresh_millihz() else {
                return;
            };
            if timing.pixel_clock_hz > max_clock || !pushbuf::supports_timing(timing) {
                return;
            }
            let pitch = u64::from(self.pitch_bytes);
            if pushbuf::minimum_pitch(timing.horizontal.active as u16) > self.pitch_bytes {
                return;
            }
            let Some(bytes) = pitch.checked_mul(u64::from(timing.vertical.active)) else {
                return;
            };
            let bytes = bytes.next_multiple_of(4096);
            if self.buffers.iter().any(|buffer| bytes > buffer.range.bytes)
                || (max_scanout_bytes != 0 && bytes > max_scanout_bytes)
            {
                return;
            }
            let hz = (refresh + 500) / 1000;
            let duplicate = out.iter().any(|existing: &Timing| {
                existing.horizontal.active == timing.horizontal.active
                    && existing.vertical.active == timing.vertical.active
                    && existing
                        .refresh_millihz()
                        .is_some_and(|r| (r + 500) / 1000 == hz)
            });
            if !duplicate {
                let _ = out.try_reserve(1);
                if out.capacity() > out.len() {
                    out.push(timing);
                }
            }
        };
        // Keep EDID order stable across mode changes so IOFramebuffer IDs do
        // not change when a different timing becomes active.
        for mode in &self.edid.modes {
            push_unique(mode.timing);
        }
        push_unique(self.timing);
        out
    }
}

#[derive(Clone, Copy, Debug)]
struct DisplayObjects {
    common: u32,
    display: u32,
}

#[derive(Clone, Copy)]
pub struct ConnectionProbe {
    session: RmSession,
    common: u32,
    supported: u32,
    pub initial: u32,
}

impl ConnectionProbe {
    /// One sample for the delayed worker. Retry replies are handled on a later tick.
    pub fn sample(self, backend: &mut dyn DisplayBackend) -> Result<u32, DisplayError> {
        let request = GetConnectState {
            subdevice_instance: self.session.subdevice_instance,
            display_mask: self.supported,
            ..Default::default()
        };
        let mut payload = request.encode();
        let command = GetConnectState::COMMAND;
        let status = backend
            .rm_control(self.session.client, self.common, command, &mut payload)
            .map_err(|error| DisplayError::Control { command, error })?;
        check_status(command, status)?;
        Ok(GetConnectState::decode(&payload).display_mask & self.supported)
    }
}

struct ConnectedOutput {
    display_id: u32,
    num_heads: u32,
    hdmi: bool,
    edid: Edid,
}

// One state per display session. State transitions need no heap allocation.
#[allow(clippy::large_enum_variant)]
enum State {
    New,
    Discovering(DisplayObjects),
    Active(ActiveDisplay),
    NeedsReset,
}

pub struct Stage2 {
    session: RmSession,
    instmem: InstMem,
    state: State,
    connections: Option<ConnectionProbe>,
}

impl Stage2 {
    pub const fn new(session: RmSession) -> Self {
        Self {
            session,
            instmem: InstMem::new(),
            state: State::New,
            connections: None,
        }
    }

    pub fn connection_probe(&self) -> Option<ConnectionProbe> {
        self.connections
    }

    pub fn active(&self) -> Option<&ActiveDisplay> {
        match &self.state {
            State::Active(display) => Some(display),
            _ => None,
        }
    }

    /// The backend must quiesce the session and clear/re-register instmem
    /// before starting a new Stage2 after an ambiguous hardware result.
    pub fn needs_reset(&self) -> bool {
        matches!(self.state, State::NeedsReset)
    }

    /// Prefers an advertised 1080p240 timing on a connected DP or HDMI output.
    pub fn bring_up(
        &mut self,
        backend: &mut dyn DisplayBackend,
    ) -> Result<&ActiveDisplay, DisplayError> {
        let objects = match self.state {
            State::Active(_) => return Err(DisplayError::AlreadyActive),
            State::NeedsReset => return Err(DisplayError::NeedsReset),
            State::Discovering(objects) => objects,
            State::New => {
                let RmSession {
                    client,
                    device,
                    subdevice,
                    ..
                } = self.session;
                if client == 0 || device == 0 || subdevice == 0 {
                    return Err(DisplayError::InvalidSession);
                }
                self.state = State::NeedsReset;
                // Parent handles follow nvidia_rs_modeset.c:1060–1098.
                let common = self.alloc(backend, device, NV04_DISPLAY_COMMON, &mut [])?;
                let display = self.alloc(backend, device, NVC570_DISPLAY, &mut [])?;
                self.alloc(backend, subdevice, NVC371_DISP_SF_USER, &mut [])?;
                let objects = DisplayObjects { common, display };
                self.state = State::Discovering(objects);
                objects
            }
        };
        let output = self.probe(backend, objects.common)?;
        // The backend retains every resource after partial channel setup or
        // hardware programming. Discovery failures can be retried in place.
        self.state = State::NeedsReset;
        let display = self.enable(backend, objects, output)?;
        self.state = State::Active(display);
        self.active().ok_or(DisplayError::NotActive)
    }

    /// Switches to an EDID timing within the live link and existing surfaces.
    /// Preserve the established pitch and mappings until surface resizing is supported.
    pub fn set_mode(
        &mut self,
        backend: &mut dyn DisplayBackend,
        width: u32,
        height: u32,
        refresh_millihz: u32,
    ) -> Result<&ActiveDisplay, DisplayError> {
        let State::Active(display) = &mut self.state else {
            return Err(if self.needs_reset() {
                DisplayError::NeedsReset
            } else {
                DisplayError::NotActive
            });
        };
        let max_clock = display.max_clock_hz();
        let timing = select_requested_mode(&display.edid, max_clock, width, height, refresh_millihz)
            .ok_or(DisplayError::ModeUnavailable)?;
        let same_size = timing.horizontal.active == display.timing.horizontal.active
            && timing.vertical.active == display.timing.vertical.active;
        if same_size
            && let (Some(target_hz), Some(current_hz)) =
                (timing.refresh_millihz(), display.timing.refresh_millihz())
            && target_hz.abs_diff(current_hz) <= 500
        {
            return self.active().ok_or(DisplayError::NotActive);
        }

        let display_id = display.display_id;
        let head = display.head;
        let sor = display.sor;
        let protocol = display.protocol;
        let core = display.core;
        let window = display.window;
        let current_link = display.dp_link;
        let pitch_bytes = display.pitch_bytes;
        let front_memory = display.buffers[display.front_buffer];
        let format = display.format;

        let bytes =
            (u64::from(pitch_bytes) * u64::from(timing.vertical.active)).next_multiple_of(4096);
        if pushbuf::minimum_pitch(timing.horizontal.active as u16) > pitch_bytes
            || display.buffers.iter().any(|buffer| bytes > buffer.range.bytes)
        {
            return Err(DisplayError::ModeUnavailable);
        }

        let new_link = if matches!(protocol, OutputProtocol::DpA | OutputProtocol::DpB) {
            if let Some(link) = current_link
                && link.fits_rgb8(timing.pixel_clock_hz)
            {
                Some(link)
            } else {
                // Do not flush SOR or call DP_CTRL (0x731343) on TU106 until
                // link retraining is fixed; fail cleanly without dropping signal.
                return Err(DisplayError::InsufficientLinkBandwidth);
            }
        } else {
            None
        };

        let route = CoreRoute {
            head,
            window: window.channel.instance(),
            sor,
            display_id,
            protocol,
        };
        let surface = WindowSurface {
            width: timing.horizontal.active as u16,
            height: timing.vertical.active as u16,
            pitch_bytes,
            format,
            context_dma: front_memory.context_dma,
            offset_bytes: 0,
        };
        let mut core_words = [0; CORE_MODESET_WORDS];
        let core_packet = pushbuf::encode_core_modeset(&timing, route, &mut core_words)
            .map_err(DisplayError::Encode)?;
        let mut window_words = [0; WINDOW_FLIP_WORDS];
        let window_packet =
            pushbuf::encode_window_flip(&surface, &mut window_words).map_err(DisplayError::Encode)?;

        match submit_initial(backend, core, Some(core_packet), window, window_packet) {
            Ok(()) => {
                if let State::Active(display) = &mut self.state {
                    display.timing = timing;
                    display.dp_link = new_link;
                    display.pitch_bytes = pitch_bytes;
                    display.buffers[display.front_buffer] = front_memory;
                    display.reuse_window = false;
                }
                self.active().ok_or(DisplayError::NotActive)
            }
            Err(
                error @ DisplayError::Submit {
                    error: SubmitError::CompletionUnknown(_),
                    ..
                },
            ) => {
                self.state = State::NeedsReset;
                Err(error)
            }
            Err(error) => Err(error),
        }
    }

    /// Presents one of the two established scanout buffers.
    pub fn flip(
        &mut self,
        backend: &mut dyn DisplayBackend,
        index: usize,
    ) -> Result<(), DisplayError> {
        let State::Active(display) = &mut self.state else {
            return Err(if self.needs_reset() {
                DisplayError::NeedsReset
            } else {
                DisplayError::NotActive
            });
        };
        if index >= display.buffers.len() {
            return Err(DisplayError::InvalidBuffer);
        }
        if index == display.front_buffer {
            return Ok(());
        }
        match submit_window(backend, display, index) {
            Ok(()) => {
                display.front_buffer = index;
                Ok(())
            }
            Err(
                error @ DisplayError::Submit {
                    error: SubmitError::CompletionUnknown(_),
                    ..
                },
            ) => {
                self.state = State::NeedsReset;
                Err(error)
            }
            Err(error) => Err(error),
        }
    }

    fn probe(
        &mut self,
        backend: &mut dyn DisplayBackend,
        common: u32,
    ) -> Result<ConnectedOutput, DisplayError> {
        let subdevice_instance = self.session.subdevice_instance;
        let num_heads = self.control(
            backend,
            common,
            GetNumHeads {
                subdevice_instance,
                ..Default::default()
            },
        )?;
        if !(1..=u32::from(pushbuf::HEAD_COUNT)).contains(&num_heads.num_heads) {
            return Err(invalid_reply(GetNumHeads::COMMAND));
        }
        let supported = self.control(
            backend,
            common,
            GetSupportedDisplays {
                subdevice_instance,
                ..Default::default()
            },
        )?;
        if supported.display_mask == 0 {
            return Err(DisplayError::NoConnectedOutput);
        }
        let connected = self.connected_mask(backend, common, supported.display_mask)?;
        self.connections = Some(ConnectionProbe {
            session: self.session,
            common,
            supported: supported.display_mask,
            initial: connected,
        });
        let mut no_mode = DisplayError::NoConnectedOutput;
        for bit in 0..32 {
            let display_id = 1 << bit;
            if connected & display_id == 0 {
                continue;
            }
            let display_type = self.control(
                backend,
                common,
                GetType {
                    subdevice_instance,
                    display_id,
                    ..Default::default()
                },
            )?;
            if display_type.display_type != DISPLAY_TYPE_DFP {
                continue;
            }
            let data = self.control(
                backend,
                common,
                GetConnectorData {
                    subdevice_instance,
                    display_id,
                    ..Default::default()
                },
            )?;
            let connectors = data
                .connectors()
                .ok_or(invalid_reply(GetConnectorData::COMMAND))?;
            let hdmi = connectors.iter().any(|entry| entry.is_hdmi());
            if !hdmi && !connectors.iter().any(|entry| entry.is_display_port()) {
                continue;
            }
            let edid = match self.read_edid(backend, common, display_id) {
                Ok(edid) => edid,
                Err(error @ DisplayError::Edid(_)) => {
                    no_mode = error;
                    continue;
                }
                Err(error) => return Err(error),
            };
            let limit = if hdmi {
                edid.hdmi.tmds_limit()
            } else {
                u64::MAX
            };
            if select_mode(&edid, limit).is_some() {
                return Ok(ConnectedOutput {
                    display_id,
                    num_heads: num_heads.num_heads,
                    hdmi,
                    edid,
                });
            }
            no_mode = DisplayError::ModeUnavailable;
        }
        Err(no_mode)
    }

    fn connected_mask(
        &self,
        backend: &mut dyn DisplayBackend,
        common: u32,
        supported: u32,
    ) -> Result<u32, DisplayError> {
        let request = GetConnectState {
            subdevice_instance: self.session.subdevice_instance,
            display_mask: supported,
            ..Default::default()
        };
        // nvidia_rs_modeset.c:1585–1602. RM supplies the probe retry delay.
        for attempt in 1..=PROBE_ATTEMPTS {
            let (reply, status) = self.exchange(backend, common, request)?;
            match status {
                0 => return Ok(reply.display_mask & supported),
                NV_ERR_NOT_READY if attempt < PROBE_ATTEMPTS => {
                    probe_delay(backend, reply.retry_time_ms);
                }
                status => return Err(rm_error(GetConnectState::COMMAND, status)),
            }
        }
        Err(rm_error(GetConnectState::COMMAND, NV_ERR_NOT_READY))
    }

    fn read_edid(
        &self,
        backend: &mut dyn DisplayBackend,
        common: u32,
        display_id: u32,
    ) -> Result<Edid, DisplayError> {
        let request = GetEdid {
            subdevice_instance: self.session.subdevice_instance,
            display_id,
            buffer_size: rm_ctrl::EDID_MAX_BYTES as u32,
            flags: 0,
        };
        let mut bytes = [0; rm_ctrl::EDID_PAYLOAD_BYTES];
        request.encode(&mut bytes);
        self.raw_control(backend, common, GetEdid::COMMAND, &mut bytes)?;
        let (_, data) = GetEdid::decode(&bytes).ok_or(invalid_reply(GetEdid::COMMAND))?;
        Edid::parse(data).map_err(DisplayError::Edid)
    }

    fn enable(
        &mut self,
        backend: &mut dyn DisplayBackend,
        objects: DisplayObjects,
        output: ConnectedOutput,
    ) -> Result<ActiveDisplay, DisplayError> {
        let ConnectedOutput {
            display_id,
            num_heads,
            hdmi,
            edid,
        } = output;
        let subdevice_instance = self.session.subdevice_instance;
        // Ask before allocating channels so RM can still report the boot route.
        let (head, window_index, active_route) =
            self.scanout_route(backend, objects.common, display_id, num_heads)?;
        let core = self.allocate_channel(backend, objects.display, Channel::Core, head)?;
        let window = self.allocate_channel(
            backend,
            objects.display,
            Channel::Window(window_index),
            head,
        )?;
        if core.ring.context_dma == window.ring.context_dma
            || ranges_overlap([core.ring, window.ring])
        {
            return Err(DisplayError::InvalidMemory);
        }
        let (mut physical, mut params) = rm_ctrl::cursor_channel(head);
        self.register_pushbuffer(backend, &mut physical)?;
        self.alloc(backend, objects.display, pushbuf::NVC57A, &mut params)?;

        let allocation = self.control(
            backend,
            objects.common,
            DfpAssignSor {
                subdevice_instance,
                display_id,
                ..Default::default()
            },
        )?;
        let sor = allocation
            .single_stream_sor(display_id)
            .ok_or(DisplayError::NoSorAssignment)?;
        let output = self.control(
            backend,
            objects.common,
            GetOrInfo {
                subdevice_instance,
                display_id,
                ..Default::default()
            },
        )?;
        let protocol = match (output.or_type, output.protocol) {
            (OUTPUT_RESOURCE_SOR, 1) => OutputProtocol::SingleTmdsA,
            (OUTPUT_RESOURCE_SOR, 2) => OutputProtocol::SingleTmdsB,
            (OUTPUT_RESOURCE_SOR, 5) => OutputProtocol::DualTmds,
            (OUTPUT_RESOURCE_SOR, 8 | 9) if !hdmi => {
                if output.protocol == 8 {
                    OutputProtocol::DpA
                } else {
                    OutputProtocol::DpB
                }
            }
            _ => return Err(DisplayError::UnsupportedOutputResource),
        };
        let (timing, dp_link, preserve_raster) = match protocol {
            OutputProtocol::DpA | OutputProtocol::DpB => {
                let active_head = (active_route && output.index == u32::from(sor)).then_some(head);
                let (timing, link, preserve_raster) =
                    self.train_link(backend, objects, sor, display_id, &edid, active_head)?;
                (timing, Some(link), preserve_raster)
            }
            _ => {
                // A dual-mode DP adapter uses single-link TMDS.
                let limit = if hdmi || protocol == OutputProtocol::DualTmds {
                    edid.hdmi.tmds_limit()
                } else {
                    edid.hdmi.tmds_limit().min(165_000_000)
                };
                let timing = select_mode(&edid, limit).ok_or(DisplayError::ModeUnavailable)?;
                (timing, None, false)
            }
        };
        let route = CoreRoute {
            head,
            window: window_index,
            sor,
            display_id,
            protocol,
        };
        let mut layout = ScanoutLayout {
            width: timing.horizontal.active,
            height: timing.vertical.active,
            pitch_bytes: pushbuf::minimum_pitch(timing.horizontal.active as u16),
        };
        let boot_layout = if preserve_raster {
            backend
                .boot_window_layout(route, layout)
                .map_err(|error| DisplayError::Submit {
                    channel: window.channel,
                    error: SubmitError::BeforePut(error),
                })?
        } else {
            None
        };
        if let Some(boot) = boot_layout {
            layout.pitch_bytes = boot.pitch_bytes;
        }
        let reuse_window = boot_layout.is_some();
        let front_usage = if reuse_window {
            MemoryUse::BootScanout(layout)
        } else {
            MemoryUse::Scanout(layout)
        };
        let back_usage = MemoryUse::Scanout(layout);
        let bytes =
            (u64::from(layout.pitch_bytes) * u64::from(layout.height)).next_multiple_of(4096);
        let buffers = [
            self.allocate_memory(backend, front_usage, bytes)?,
            self.allocate_memory(backend, back_usage, bytes)?,
        ];
        if buffers[0].context_dma == buffers[1].context_dma || ranges_overlap(buffers) {
            return Err(DisplayError::InvalidMemory);
        }
        for buffer in buffers {
            self.bind(backend, buffer, window.channel)?;
        }
        let mut core_words = [0; CORE_MODESET_WORDS];
        let core_packet = if reuse_window {
            Ok(None)
        } else if preserve_raster {
            pushbuf::encode_core_window_binding(timing, head, window_index, &mut core_words)
                .map(Some)
        } else {
            pushbuf::encode_core_modeset(&timing, route, &mut core_words).map(Some)
        }
        .map_err(DisplayError::Encode)?;
        if hdmi {
            if edid.hdmi.scdc {
                self.control(
                    backend,
                    objects.common,
                    SetHdmiSinkCaps {
                        subdevice_instance,
                        display_id,
                        caps: u32::from(edid.hdmi.tmds_limit() > 340_000_000)
                            | (u32::from(edid.hdmi.low_rate_scrambling) << 1)
                            | (1 << 2),
                    },
                )?;
            }
            self.control(
                backend,
                objects.common,
                SetHdmiEnable {
                    subdevice_instance,
                    display_id,
                    enable: 1,
                },
            )?;
        }
        if !preserve_raster {
            self.control(
                backend,
                objects.common,
                SetMonitorPower {
                    subdevice_instance,
                    display_id,
                    power_state: 1,
                    head: u32::from(head),
                    ..Default::default()
                },
            )?;
        }
        let display = ActiveDisplay {
            display_id,
            head,
            sor,
            timing,
            edid,
            protocol,
            dp_link,
            pitch_bytes: layout.pitch_bytes,
            buffers,
            front_buffer: 0,
            core,
            window,
            hdmi,
            reuse_window,
            format: boot_layout.map_or(PixelFormat::X8R8G8B8, |boot| boot.format),
        };
        let mut window_words = [0; WINDOW_FLIP_WORDS];
        let window_packet =
            pushbuf::encode_window_flip(&display.surface(0), &mut window_words)
                .map_err(DisplayError::Encode)?;
        // The reference C5 commit kicks Core first and Window immediately after;
        // it does not wait for Core GET before publishing Window PUT. TU106's
        // WAIT_FOR_UPD state can depend on the associated Window update.
        submit_initial(backend, core, core_packet, window, window_packet)?;
        if reuse_window {
            backend
                .confirm_boot_window(window.channel, display.buffers[0].context_dma)
                .map_err(|error| DisplayError::Submit {
                    channel: window.channel,
                    error,
                })?;
        }
        Ok(display)
    }

    fn scanout_route(
        &self,
        backend: &mut dyn DisplayBackend,
        common: u32,
        display_id: u32,
        num_heads: u32,
    ) -> Result<(u8, u8, bool), DisplayError> {
        let subdevice_instance = self.session.subdevice_instance;
        // ctrl0073system.h: flags zero also reports firmware-established routes.
        let active_head = (0..num_heads).find(|&head| {
            self.control(
                backend,
                common,
                GetActiveDisplay {
                    subdevice_instance,
                    head,
                    ..Default::default()
                },
            )
            .is_ok_and(|reply| reply.display_id & display_id != 0)
        });
        let head = active_head.unwrap_or(0) as u8;
        let assignment = self.control(
            backend,
            common,
            GetHeadWindowAssignment {
                subdevice_instance,
                ..Default::default()
            },
        );
        match assignment {
            Ok(reply) => reply
                .head_masks
                .to_le_bytes()
                .iter()
                .position(|mask| mask & (1 << head) != 0)
                .map(|window| (head, window as u8, active_head.is_some()))
                .ok_or(DisplayError::NoWindowAssignment),
            // Older RM implementations may not expose this query. Retain the
            // established head-0 route and use the per-head window convention
            // of nvidia_rs_modeset.c:kms_init_rm_display_session otherwise.
            Err(DisplayError::Rm { status: 0x56, .. }) => Ok((head, head, active_head.is_some())),
            Err(error) => Err(error),
        }
    }

    fn allocate_channel(
        &mut self,
        backend: &mut dyn DisplayBackend,
        parent: u32,
        channel: Channel,
        head: u8,
    ) -> Result<DmaChannel, DisplayError> {
        let ring = self.allocate_memory(
            backend,
            MemoryUse::Pushbuffer,
            u64::from(pushbuf::RING_BYTES),
        )?;
        let class = channel.class();
        // gsp_route.rs:5465–5585 installs the physical pushbuffer before RM_ALLOC.
        let mut physical = rm_ctrl::display_channel_pushbuffer(
            class,
            channel.instance(),
            ring.range.base,
            ring.range.bytes - 1,
        );
        self.register_pushbuffer(backend, &mut physical)?;
        let rm_handle = self.alloc(
            backend,
            parent,
            class,
            &mut rm_ctrl::dma_channel_alloc(channel.instance(), ring.context_dma),
        )?;
        self.bind(backend, ring, channel)?;
        Ok(DmaChannel {
            channel,
            head,
            rm_handle,
            ring,
        })
    }

    fn register_pushbuffer(
        &self,
        backend: &mut dyn DisplayBackend,
        physical: &mut [u8],
    ) -> Result<(), DisplayError> {
        let command = rm_ctrl::INTERNAL_DISPLAY_CHANNEL_PUSHBUFFER;
        let status = backend
            .internal_control(command, physical)
            .map_err(|error| DisplayError::Control { command, error })?;
        check_status(command, status)
    }

    fn allocate_memory(
        &self,
        backend: &mut dyn DisplayBackend,
        usage: MemoryUse,
        bytes: u64,
    ) -> Result<DisplayMemory, DisplayError> {
        let memory = backend
            .allocate_memory(self.session, usage, bytes, 4096)
            .map_err(|error| DisplayError::Memory { usage, error })?;
        let valid = match usage {
            MemoryUse::Pushbuffer => {
                memory.range.aperture == Aperture::CoherentSystem && memory.range.bytes == bytes
            }
            // R580 nvkms-surface.c:402-450: discrete GPUs cannot scan out
            // ISO surfaces from system memory; scanout must live in VRAM.
            MemoryUse::Scanout(_) | MemoryUse::BootScanout(_) => {
                memory.range.aperture == Aperture::Vram && memory.range.bytes >= bytes
            }
        };
        if !valid || memory.context_dma == 0 {
            return Err(DisplayError::InvalidMemory);
        }
        ContextDma::pitch(memory.range, false).map_err(DisplayError::Dma)?;
        Ok(memory)
    }

    fn bind(
        &mut self,
        backend: &mut dyn DisplayBackend,
        memory: DisplayMemory,
        channel: Channel,
    ) -> Result<(), DisplayError> {
        let descriptor = ContextDma::pitch(memory.range, false).map_err(DisplayError::Dma)?;
        let key = BindingKey {
            client: self.session.client,
            context_dma: memory.context_dma,
            channel: channel.number(),
        };
        self.instmem
            .bind(backend, key, descriptor)
            .map_err(DisplayError::InstMem)?;
        Ok(())
    }

    fn train_link(
        &self,
        backend: &mut dyn DisplayBackend,
        objects: DisplayObjects,
        sor: u8,
        display_id: u32,
        edid: &Edid,
        active_head: Option<u8>,
    ) -> Result<(Timing, DpLink, bool), DisplayError> {
        let caps = self.control(
            backend,
            objects.common,
            DpGetCaps {
                subdevice_instance: self.session.subdevice_instance,
                sor: u32::from(sor),
                ..Default::default()
            },
        )?;
        // DPCD 0x000–0x002: revision, MAX_LINK_RATE and MAX_LANE_COUNT.
        let sink_caps = self.read_dpcd(backend, objects.common, display_id, 0)?;
        let maximum = max_link(&caps, sink_caps)?;
        if let Some(link) = self.probe_trained_link(backend, objects.common, display_id, maximum) {
            let limit = link.rgb8_clock_limit();
            if let Some(timing) = active_head
                .and_then(|head| backend.active_raster(head))
                .and_then(|raster| match_active_timing(edid, limit, raster))
            {
                return Ok((timing, link, true));
            }
            // DP_CTRL rejected even SKIP_HW_PROGRAMMING on the locked TU106
            // link. Keep it running during a full Core modeset as well.
            if let Some(timing) = select_mode(edid, limit) {
                return Ok((timing, link, false));
            }
        }
        let timing = select_mode(edid, maximum.rgb8_clock_limit())
            .ok_or(DisplayError::InsufficientLinkBandwidth)?;
        let mut requested = maximum;
        requested.rate_code = [0x06, 0x0a, 0x14, 0x1e]
            .into_iter()
            .find(|&rate_code| {
                rate_code <= maximum.rate_code
                    && DpLink {
                        rate_code,
                        ..maximum
                    }
                    .fits_rgb8(timing.pixel_clock_hz)
            })
            .ok_or(DisplayError::InsufficientLinkBandwidth)?;

        self.set_flush(backend, objects.display, sor, true)?;
        let trained = self.run_training(
            backend,
            objects.common,
            display_id,
            requested,
            maximum,
            timing.pixel_clock_hz,
        );
        let flush = self.set_flush(backend, objects.display, sor, false);
        let link = trained?;
        flush?;
        let timing = select_mode(edid, link.rgb8_clock_limit())
            .ok_or(DisplayError::InsufficientLinkBandwidth)?;
        Ok((timing, link, false))
    }

    fn run_training(
        &self,
        backend: &mut dyn DisplayBackend,
        common: u32,
        display_id: u32,
        requested: DpLink,
        maximum: DpLink,
        pixel_clock_hz: u64,
    ) -> Result<DpLink, DisplayError> {
        let mut request = DpControl {
            subdevice_instance: self.session.subdevice_instance,
            display_id,
            command: DP_SET_LANES_AND_RATE | DP_SET_ENHANCED_FRAMING,
            data: requested.control_data(),
            ..Default::default()
        };
        let (reply, status) = self.exchange(backend, common, request)?;
        if let Ok(link) = trained_link(reply, status, maximum)
            && link.fits_rgb8(pixel_clock_hz)
        {
            return Ok(link);
        }
        if status == NV_ERR_NOT_READY {
            probe_delay(backend, reply.retry_time_ms);
        }
        request.command |= DP_FALLBACK_CONFIG;
        let (reply, status) = self.exchange(backend, common, request)?;
        if let Ok(link) = trained_link(reply, status, maximum) {
            return Ok(link);
        }
        // Try the other mutually supported rates if RM rejected training.
        if status != 0 {
            let candidates = [0x1e, 0x14, 0x0a, 0x06]
                .into_iter()
                .filter(|&rate| rate <= maximum.rate_code && rate != requested.rate_code);
            for rate in candidates {
                request.data = DpLink {
                    rate_code: rate,
                    ..requested
                }
                .control_data();
                let (rep2, st2) = self.exchange(backend, common, request)?;
                if let Ok(link) = trained_link(rep2, st2, maximum) {
                    return Ok(link);
                }
            }
        }
        trained_link(reply, status, maximum)
    }

    fn probe_trained_link(
        &self,
        backend: &mut dyn DisplayBackend,
        common: u32,
        display_id: u32,
        maximum: DpLink,
    ) -> Option<DpLink> {
        let tx = self
            .control(
                backend,
                common,
                DpGetLinkConfig {
                    subdevice_instance: self.session.subdevice_instance,
                    display_id,
                    ..Default::default()
                },
            )
            .ok()?;
        if tx.lanes == 0 || tx.dp2_link_bw != 0 || tx.fec_enabled != 0 {
            return None;
        }
        // R580.178.04 dpcd.h: SET_POWER, LINK_BW, LANE_COUNT_SET and
        // LANE0_1_STATUS through LANE_ALIGN_STATUS_UPDATED. See also
        // core/nv-core/src/gpu/dp_aux.rs:is_link_trained for the status bits.
        let [power] = self.read_dpcd(backend, common, display_id, 0x600).ok()?;
        if power & 7 != 1 {
            return None;
        }
        let [rate_code, lane_config] = self.read_dpcd(backend, common, display_id, 0x100).ok()?;
        let link = DpLink {
            rate_code,
            lanes: lane_config & 0x1f,
            enhanced_framing: lane_config & 0x80 != 0,
        };
        if !link.within(maximum)
            || tx.lanes != u32::from(link.lanes)
            || tx.link_bw != u32::from(link.rate_code)
        {
            return None;
        }
        let [lanes01, lanes23, alignment] =
            self.read_dpcd(backend, common, display_id, 0x202).ok()?;
        let lane_status = u16::from_le_bytes([lanes01, lanes23]);
        let locked = (0..link.lanes).all(|lane| (lane_status >> (4 * lane)) & 7 == 7);
        (locked && alignment & 1 != 0).then_some(link)
    }

    fn read_dpcd<const N: usize>(
        &self,
        backend: &mut dyn DisplayBackend,
        common: u32,
        display_id: u32,
        address: u32,
    ) -> Result<[u8; N], DisplayError> {
        let mut data = [0; N];
        let mut received = 0;
        let mut retries = 0;
        while received < data.len() {
            let remaining = (data.len() - received).min(16);
            let request = DpAux {
                subdevice_instance: self.session.subdevice_instance,
                display_id,
                command: 9, // Native AUX read.
                address: address + received as u32,
                size: (remaining - 1) as u32,
                ..Default::default()
            };
            let (reply, status) = self.exchange(backend, common, request)?;
            if status == NV_ERR_NOT_READY || (status == 0 && reply.reply_type == 2) {
                retries += 1;
                if retries < PROBE_ATTEMPTS {
                    probe_delay(backend, reply.retry_time_ms);
                    continue;
                }
            }
            check_status(DpAux::COMMAND, status)?;
            if reply.reply_type != 0 {
                return Err(DisplayError::AuxReply {
                    reply_type: reply.reply_type,
                });
            }
            let count = reply.size as usize;
            if !(1..=remaining).contains(&count) {
                return Err(invalid_reply(DpAux::COMMAND));
            }
            data[received..received + count].copy_from_slice(&reply.data[..count]);
            received += count;
            retries = 0;
        }
        Ok(data)
    }

    fn set_flush(
        &self,
        backend: &mut dyn DisplayBackend,
        display: u32,
        sor: u8,
        enable: bool,
    ) -> Result<(), DisplayError> {
        self.control(
            backend,
            display,
            SetSorFlushMode {
                subdevice_instance: self.session.subdevice_instance,
                sor: u32::from(sor),
                enable: u8::from(enable),
                immediate: u8::from(!enable),
                // R580 ctrl5070or.h: entry affects the SOR. Exit must release
                // every flushed head, including any firmware-selected head.
                head_mask: if enable { 0 } else { u32::MAX },
                ..Default::default()
            },
        )?;
        Ok(())
    }

    fn alloc(
        &self,
        backend: &mut dyn DisplayBackend,
        parent: u32,
        class: u32,
        params: &mut [u8],
    ) -> Result<u32, DisplayError> {
        let handle = backend
            .rm_alloc(self.session.client, parent, class, params)
            .map_err(|error| DisplayError::Allocation { class, error })?;
        if handle == 0 {
            return Err(DisplayError::InvalidSession);
        }
        Ok(handle)
    }

    fn raw_control(
        &self,
        backend: &mut dyn DisplayBackend,
        handle: u32,
        command: u32,
        payload: &mut [u8],
    ) -> Result<(), DisplayError> {
        let status = backend
            .rm_control(self.session.client, handle, command, payload)
            .map_err(|error| DisplayError::Control { command, error })?;
        check_status(command, status)
    }

    fn exchange<C: RmControl>(
        &self,
        backend: &mut dyn DisplayBackend,
        handle: u32,
        request: C,
    ) -> Result<(C, u32), DisplayError> {
        let mut payload = request.encode();
        let status = backend
            .rm_control(self.session.client, handle, C::COMMAND, payload.as_mut())
            .map_err(|error| DisplayError::Control {
                command: C::COMMAND,
                error,
            })?;
        Ok((C::decode(&payload), status))
    }

    fn control<C: RmControl>(
        &self,
        backend: &mut dyn DisplayBackend,
        handle: u32,
        request: C,
    ) -> Result<C, DisplayError> {
        let (reply, status) = self.exchange(backend, handle, request)?;
        check_status(C::COMMAND, status)?;
        Ok(reply)
    }
}

fn select_requested_mode(
    edid: &Edid,
    max_clock_hz: u64,
    width: u32,
    height: u32,
    refresh_millihz: u32,
) -> Option<Timing> {
    let candidates = edid.modes.iter().filter_map(|mode| {
        let timing = mode.timing;
        let refresh = timing.refresh_millihz()?;
        (timing.horizontal.active == width
            && timing.vertical.active == height
            && timing.pixel_clock_hz <= max_clock_hz
            && pushbuf::supports_timing(timing))
        .then_some((timing, refresh))
    });
    if refresh_millihz == 0 {
        candidates
            .max_by_key(|(_, refresh)| *refresh)
            .map(|(timing, _)| timing)
    } else {
        candidates
            .filter_map(|(timing, refresh)| {
                let diff = refresh.abs_diff(u64::from(refresh_millihz));
                (diff <= 1_500).then_some((timing, diff))
            })
            .min_by_key(|(_, diff)| *diff)
            .map(|(timing, _)| timing)
    }
}

fn match_active_timing(edid: &Edid, max_clock_hz: u64, raster: ActiveRaster) -> Option<Timing> {
    edid.modes
        .iter()
        .filter_map(|mode| {
            let timing = mode.timing;
            let refresh = timing.refresh_millihz()?;
            let difference = refresh.abs_diff(u64::from(raster.refresh_millihz));
            // Frame boundaries are sampled by the sleepable worker.
            (timing.horizontal.active == raster.width
                && timing.vertical.active == raster.height
                && difference <= refresh / 50
                && timing.pixel_clock_hz <= max_clock_hz
                && pushbuf::supports_timing(timing))
            .then_some((timing, difference))
        })
        .min_by_key(|(_, difference)| *difference)
        .map(|(timing, _)| timing)
}

fn select_mode(edid: &Edid, max_clock_hz: u64) -> Option<Timing> {
    use core::cmp::Reverse;

    edid.modes
        .iter()
        .rev()
        .filter_map(|mode| {
            let timing = mode.timing;
            let refresh = timing.refresh_millihz()?;
            (timing.pixel_clock_hz <= max_clock_hz && pushbuf::supports_timing(timing))
                .then_some((mode, refresh))
        })
        .max_by_key(|(mode, refresh)| {
            let timing = mode.timing;
            let is_1080p = timing.horizontal.active == 1920 && timing.vertical.active == 1080;
            let is_240hz = is_1080p && (239_500..240_500).contains(refresh);
            let area = u64::from(timing.horizontal.active) * u64::from(timing.vertical.active);
            (
                is_240hz,
                is_1080p,
                mode.preferred,
                area,
                if is_240hz {
                    Reverse(refresh.abs_diff(240_000))
                } else {
                    Reverse(0)
                },
                *refresh,
            )
        })
        .map(|(mode, _)| mode.timing)
}

fn max_link(caps: &DpGetCaps, sink: [u8; 3]) -> Result<DpLink, DisplayError> {
    let source_rate = match caps.max_link_rate & 7 {
        1 => 0x06,
        2 => 0x0a,
        3 => 0x14,
        4 => 0x1e,
        _ => return Err(invalid_reply(DpGetCaps::COMMAND)),
    };
    let [revision, sink_rate, lane_caps] = sink;
    let lanes = lane_caps & 0x1f;
    if revision < 0x10
        || !matches!(sink_rate, 0x06 | 0x0a | 0x14 | 0x1e)
        || !matches!(lanes, 1 | 2 | 4)
    {
        return Err(invalid_reply(DpAux::COMMAND));
    }
    Ok(DpLink {
        rate_code: source_rate.min(sink_rate),
        lanes,
        enhanced_framing: lane_caps & 0x80 != 0,
    })
}

fn trained_link(reply: DpControl, status: u32, maximum: DpLink) -> Result<DpLink, DisplayError> {
    check_status(DpControl::COMMAND, status)?;
    // Link error flags exclude the CR/EQ-done lane counters in bits 8–15.
    if reply.errors & 0xe000_00f7 != 0 {
        return Err(DisplayError::LinkTraining {
            errors: reply.errors,
        });
    }
    let link = DpLink {
        rate_code: (reply.data >> 8) as u8,
        lanes: (reply.data & 0x1f) as u8,
        enhanced_framing: reply.data & (1 << 18) != 0,
    };
    if !link.within(maximum) {
        return Err(invalid_reply(DpControl::COMMAND));
    }
    Ok(link)
}

fn ranges_overlap(memory: [DisplayMemory; 2]) -> bool {
    let [a, b] = memory.map(|allocation| allocation.range);
    if a.aperture != b.aperture {
        return false;
    }
    if a.base <= b.base {
        b.base - a.base < a.bytes
    } else {
        a.base - b.base < b.bytes
    }
}

fn submit_window(
    backend: &mut dyn DisplayBackend,
    display: &ActiveDisplay,
    index: usize,
) -> Result<(), DisplayError> {
    let mut words = [0; WINDOW_FLIP_WORDS];
    let surface = display.surface(index);
    let packet = pushbuf::encode_window_flip(&surface, &mut words)
        .map_err(DisplayError::Encode)?;
    submit_channel(backend, display.window, packet)?;
    if display.reuse_window {
        let channel = display.window.channel;
        backend
            .confirm_boot_window(channel, surface.context_dma)
            .map_err(|error| DisplayError::Submit { channel, error })?;
    }
    Ok(())
}

fn submit_channel(
    backend: &mut dyn DisplayBackend,
    channel: DmaChannel,
    packet: &[u32],
) -> Result<(), DisplayError> {
    let submit_error = |error| DisplayError::Submit {
        channel: channel.channel,
        error,
    };
    let put = backend.kickoff(channel, packet).map_err(submit_error)?;
    backend.wait_update(channel, put).map_err(submit_error)
}

fn submit_initial(
    backend: &mut dyn DisplayBackend,
    core: DmaChannel,
    core_packet: Option<&[u32]>,
    window: DmaChannel,
    window_packet: &[u32],
) -> Result<(), DisplayError> {
    let core_put = if let Some(packet) = core_packet {
        Some(
            backend
                .kickoff(core, packet)
                .map_err(|error| DisplayError::Submit {
                    channel: core.channel,
                    error,
                })?,
        )
    } else {
        None
    };
    let window_put =
        backend
            .kickoff(window, window_packet)
            .map_err(|error| DisplayError::Submit {
                channel: window.channel,
                // Core PUT may already have changed hardware state even when
                // Window fails before its own PUT. A retry cannot assume the old mode.
                error: match (core_put, error) {
                    (Some(_), SubmitError::BeforePut(error)) => SubmitError::CompletionUnknown(error),
                    (_, error) => error,
                },
            })?;
    // C57D's WAIT_FOR_UPD does not retire until the paired C57E assembly has
    // committed.  Both PUTs are already published above, so retire Window
    // first; waiting on Core first can leave it stuck in WAIT_FOR_UPD (0x65)
    // even though the Window update is ready to satisfy the transaction.
    backend
        .wait_update(window, window_put)
        .map_err(|error| DisplayError::Submit {
            channel: window.channel,
            error,
        })?;
    if let Some(put) = core_put {
        backend
            .wait_update(core, put)
            .map_err(|error| DisplayError::Submit {
                channel: core.channel,
                error,
            })?;
    }
    Ok(())
}

fn probe_delay(backend: &mut dyn DisplayBackend, milliseconds: u32) {
    let duration = if milliseconds == 0 {
        20
    } else {
        milliseconds.min(100)
    };
    backend.delay_ms(duration);
}

fn invalid_reply(command: u32) -> DisplayError {
    DisplayError::InvalidReply { command }
}

fn rm_error(command: u32, status: u32) -> DisplayError {
    DisplayError::Rm { command, status }
}

fn check_status(command: u32, status: u32) -> Result<(), DisplayError> {
    if status == 0 {
        Ok(())
    } else {
        Err(rm_error(command, status))
    }
}
