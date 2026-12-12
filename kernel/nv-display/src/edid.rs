//! EDID 1.3/1.4 timings, CTA video blocks, and DisplayID Type I and VII.

use alloc::vec::Vec;

pub const BLOCK_BYTES: usize = 128;
const HEADER: [u8; 8] = [0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0];
const CTA: u8 = 0x02;
const DISPLAY_ID: u8 = 0x70;
const DTD_BYTES: usize = 18;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EdidError {
    BlockCount,
    Header,
    Version,
    Checksum { block: usize },
    InvalidCta { block: usize },
    InvalidDisplayId { block: usize },
    DisplayIdChecksum { block: usize },
    InvalidTiming { block: usize },
    OutOfMemory,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AxisTiming {
    pub active: u32,
    pub front_porch: u32,
    pub sync_width: u32,
    pub back_porch: u32,
}

impl AxisTiming {
    fn from_blanking(
        active: u32,
        blanking: u32,
        front_porch: u32,
        sync_width: u32,
    ) -> Option<Self> {
        let back_porch = blanking.checked_sub(front_porch)?.checked_sub(sync_width)?;
        if active == 0 || sync_width == 0 {
            return None;
        }
        Some(Self {
            active,
            front_porch,
            sync_width,
            back_porch,
        })
    }

    pub fn total(self) -> u64 {
        u64::from(self.active)
            + u64::from(self.front_porch)
            + u64::from(self.sync_width)
            + u64::from(self.back_porch)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PhysicalSize {
    pub width_mm: u16,
    pub height_mm: u16,
}

impl PhysicalSize {
    fn new(width_mm: u16, height_mm: u16) -> Option<Self> {
        (width_mm != 0 && height_mm != 0).then_some(Self {
            width_mm,
            height_mm,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SyncPolarity {
    pub positive_hsync: bool,
    pub positive_vsync: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Timing {
    pub pixel_clock_hz: u64,
    pub horizontal: AxisTiming,
    pub vertical: AxisTiming,
    pub size_mm: Option<PhysicalSize>,
    /// Polarity is defined here for separate sync.
    pub polarity: Option<SyncPolarity>,
    /// Interlaced geometry follows the descriptor's units. EDID base and CTA
    /// DTDs specify vertical counts per field.
    pub interlaced: bool,
    /// DisplayID Type VII revision 2 and later can require YCbCr 4:2:0.
    pub ycbcr420_only: bool,
}

impl Timing {
    /// Rounded millihertz for progressive timings.
    pub fn refresh_millihz(self) -> Option<u64> {
        if self.interlaced {
            return None;
        }
        let pixels = self.horizontal.total().checked_mul(self.vertical.total())?;
        self.pixel_clock_hz
            .checked_mul(1_000)?
            .checked_add(pixels / 2)?
            .checked_div(pixels)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TimingSource {
    Base,
    Cta,
    DisplayId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DetailedMode {
    pub timing: Timing,
    pub source: TimingSource,
    pub preferred: bool,
}

fn cta_timing(vic: u8, size_mm: Option<PhysicalSize>) -> Option<Timing> {
    // CTA-861-G Table 1. The 100/120 Hz 1080p VICs share the 50/60 Hz
    // raster and double its clock. The 720p VICs cover older HDMI sinks.
    let (clock_khz, width, height, h_front, h_sync, h_back, v_front, v_sync, v_back) = match vic {
        4 => (74_250, 1280, 720, 110, 40, 220, 5, 5, 20),
        19 => (74_250, 1280, 720, 440, 40, 220, 5, 5, 20),
        16 => (148_500, 1920, 1080, 88, 44, 148, 4, 5, 36),
        31 => (148_500, 1920, 1080, 528, 44, 148, 4, 5, 36),
        32 => (74_250, 1920, 1080, 638, 44, 148, 4, 5, 36),
        33 => (74_250, 1920, 1080, 528, 44, 148, 4, 5, 36),
        34 => (74_250, 1920, 1080, 88, 44, 148, 4, 5, 36),
        63 => (297_000, 1920, 1080, 88, 44, 148, 4, 5, 36),
        64 => (297_000, 1920, 1080, 528, 44, 148, 4, 5, 36),
        _ => return None,
    };
    Some(Timing {
        pixel_clock_hz: clock_khz * 1_000,
        horizontal: AxisTiming {
            active: width,
            front_porch: h_front,
            sync_width: h_sync,
            back_porch: h_back,
        },
        vertical: AxisTiming {
            active: height,
            front_porch: v_front,
            sync_width: v_sync,
            back_porch: v_back,
        },
        size_mm,
        polarity: Some(SyncPolarity {
            positive_hsync: true,
            positive_vsync: true,
        }),
        interlaced: false,
        ycbcr420_only: false,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DisplayIdSection {
    /// EDID block containing the section, counting the base block as zero.
    pub block: usize,
    pub version: u8,
    pub revision: u8,
    pub product_type: u8,
    pub extension_count: u8,
}

#[derive(Debug)]
pub struct Edid {
    bytes: Vec<u8>,
    pub manufacturer_id: u16,
    pub product_code: u16,
    pub size_mm: Option<PhysicalSize>,
    pub modes: Vec<DetailedMode>,
    pub display_id: Vec<DisplayIdSection>,
    pub hdmi: HdmiCaps,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HdmiCaps {
    pub max_tmds_hz: u64,
    pub scdc: bool,
    pub low_rate_scrambling: bool,
}

impl HdmiCaps {
    pub fn tmds_limit(self) -> u64 {
        if self.max_tmds_hz == 0 {
            return 165_000_000;
        }
        // ctrl0073specific.h:SPECIFIC_SET_HDMI_SINK_CAPS and
        // nvidia_rs_modeset.c:kms_query_or_protocol_gsp.
        self.max_tmds_hz
            .min(if self.scdc { 600_000_000 } else { 340_000_000 })
    }
}

impl Edid {
    pub fn parse(bytes: &[u8]) -> Result<Self, EdidError> {
        let (blocks, partial) = bytes.as_chunks::<BLOCK_BYTES>();
        if blocks.is_empty() || !partial.is_empty() {
            return Err(EdidError::BlockCount);
        }
        let base = &blocks[0];
        if base[..HEADER.len()] != HEADER {
            return Err(EdidError::Header);
        }
        if base[18] != 1 || !matches!(base[19], 3 | 4) {
            return Err(EdidError::Version);
        }
        if blocks.len() != 1 + usize::from(base[126]) {
            return Err(EdidError::BlockCount);
        }
        for (block, data) in blocks.iter().enumerate() {
            if checksum(data) != 0 {
                return Err(EdidError::Checksum { block });
            }
        }

        let mut edid = Self {
            bytes: Vec::new(),
            manufacturer_id: u16::from_be_bytes([base[8], base[9]]),
            product_code: read_u16(base, 10),
            size_mm: PhysicalSize::new(u16::from(base[21]) * 10, u16::from(base[22]) * 10),
            modes: Vec::new(),
            display_id: Vec::new(),
            hdmi: HdmiCaps::default(),
        };
        // VESA E-EDID A2, §3.10. See also core/nv-core/src/gpu/display_kms.rs:43–89.
        // EDID 1.4 reserves the first base descriptor for the preferred timing.
        let (base_dtds, _) = base[54..126].as_chunks::<DTD_BYTES>();
        for (index, dtd) in base_dtds.iter().enumerate() {
            let preferred = index == 0 && (base[19] == 4 || base[24] & 2 != 0);
            edid.add_dtd(dtd, 0, TimingSource::Base, preferred)?;
        }
        for (index, ext) in blocks.iter().enumerate().skip(1) {
            match ext[0] {
                CTA => edid.add_cta(ext, index)?,
                DISPLAY_ID => edid.add_display_id(ext, index)?,
                _ => (),
            }
        }
        edid.bytes
            .try_reserve_exact(bytes.len())
            .map_err(|_| EdidError::OutOfMemory)?;
        edid.bytes.extend_from_slice(bytes);
        Ok(edid)
    }

    pub fn block(&self, index: usize) -> Option<&[u8]> {
        self.bytes
            .as_chunks::<BLOCK_BYTES>()
            .0
            .get(index)
            .map(<[_; BLOCK_BYTES]>::as_slice)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn preferred_timing(&self) -> Option<&DetailedMode> {
        self.modes
            .iter()
            .find(|mode| mode.preferred)
            .or_else(|| self.modes.first())
    }

    fn add_dtd(
        &mut self,
        dtd: &[u8],
        block: usize,
        source: TimingSource,
        preferred: bool,
    ) -> Result<(), EdidError> {
        let clock_10khz = read_u16(dtd, 0);
        if clock_10khz == 0 {
            return Ok(());
        }

        let pair = |low: usize, high: u8| u32::from(dtd[low]) | (u32::from(high) << 8);
        let sync_high = dtd[11];
        let invalid = EdidError::InvalidTiming { block };
        let horizontal = AxisTiming::from_blanking(
            pair(2, dtd[4] >> 4),
            pair(3, dtd[4] & 0x0f),
            pair(8, sync_high >> 6),
            pair(9, (sync_high >> 4) & 3),
        )
        .ok_or(invalid)?;
        let vertical = AxisTiming::from_blanking(
            pair(5, dtd[7] >> 4),
            pair(6, dtd[7] & 0x0f),
            u32::from(dtd[10] >> 4) | (u32::from((sync_high >> 2) & 3) << 4),
            u32::from(dtd[10] & 0x0f) | (u32::from(sync_high & 3) << 4),
        )
        .ok_or(invalid)?;
        let size_mm = PhysicalSize::new(
            pair(12, dtd[14] >> 4) as u16,
            pair(13, dtd[14] & 0xf) as u16,
        )
        .or(self.size_mm);
        let flags = dtd[17];
        self.push_mode(DetailedMode {
            timing: Timing {
                pixel_clock_hz: u64::from(clock_10khz) * 10_000,
                horizontal,
                vertical,
                size_mm,
                polarity: (flags & 0x18 == 0x18).then_some(SyncPolarity {
                    positive_hsync: flags & 2 != 0,
                    positive_vsync: flags & 4 != 0,
                }),
                interlaced: flags & 0x80 != 0,
                ycbcr420_only: false,
            },
            source,
            preferred,
        })
    }

    fn add_cta(&mut self, ext: &[u8], block: usize) -> Result<(), EdidError> {
        // CTA-861 extension layout. Byte 2 marks the first 18-byte DTD.
        let offset = usize::from(ext[2]);
        if offset == 0 {
            return Ok(());
        }
        if !(4..=127).contains(&offset) {
            return Err(EdidError::InvalidCta { block });
        }
        let invalid = EdidError::InvalidCta { block };
        let native_count = usize::from(ext[3] & 0xf);
        let (timings, _) = ext[offset..127].as_chunks::<DTD_BYTES>();
        if native_count > timings.len() {
            return Err(invalid);
        }
        for (index, dtd) in timings.iter().enumerate() {
            self.add_dtd(dtd, block, TimingSource::Cta, index < native_count)?;
        }
        let mut data_blocks = &ext[4..offset];
        while let Some((&tag_and_size, data)) = data_blocks.split_first() {
            let (payload, remaining) = data
                .split_at_checked(usize::from(tag_and_size & 0x1f))
                .ok_or(invalid)?;
            data_blocks = remaining;
            match (tag_and_size >> 5, payload) {
                (2, video) => {
                    for &svd in video {
                        // CTA-861-G §7.5.1. Bit 7 marks native VICs 1–64.
                        let (vic, preferred) = match svd {
                            129..=192 => (svd & 0x7f, true),
                            _ => (svd, false),
                        };
                        if let Some(timing) = cta_timing(vic, self.size_mm) {
                            self.push_mode(DetailedMode {
                                timing,
                                source: TimingSource::Cta,
                                preferred,
                            })?;
                        }
                    }
                }
                // CTA HDMI VSDB (IEEE OUI 0x000c03) and HDMI Forum SCDS.
                (3, [0x03, 0x0c, 0x00, _, _, _, rate, ..]) => {
                    self.hdmi.max_tmds_hz = self.hdmi.max_tmds_hz.max(u64::from(*rate) * 5_000_000);
                }
                (3, [0xd8, 0x5d, 0xc4, _, rate, flags, ..])
                | (7, [0x79, _, _, _, rate, flags, ..]) => {
                    self.hdmi.max_tmds_hz = self.hdmi.max_tmds_hz.max(u64::from(*rate) * 5_000_000);
                    self.hdmi.scdc |= flags & 0x80 != 0;
                    self.hdmi.low_rate_scrambling |= flags & 0x08 != 0;
                }
                _ => (),
            }
        }
        Ok(())
    }

    fn add_display_id(&mut self, ext: &[u8], block: usize) -> Result<(), EdidError> {
        // VESA DisplayID 1.x/2.x section format. The inner checksum begins at
        // the structure version, after the outer EDID extension tag.
        let version = ext[1] >> 4;
        let revision = ext[1] & 0xf;
        let invalid = EdidError::InvalidDisplayId { block };
        let end = 5 + usize::from(ext[2]);
        if end >= 127 {
            return Err(invalid);
        }
        if checksum(&ext[1..=end]) != 0 {
            return Err(EdidError::DisplayIdChecksum { block });
        }

        self.display_id
            .try_reserve(1)
            .map_err(|_| EdidError::OutOfMemory)?;
        self.display_id.push(DisplayIdSection {
            block,
            version,
            revision,
            product_type: ext[3],
            extension_count: ext[4],
        });

        let mut payload = &ext[5..end];
        while !payload.is_empty() {
            let (header, rest) = payload.split_at_checked(3).ok_or(invalid)?;
            let (data, remaining) = rest
                .split_at_checked(usize::from(header[2]))
                .ok_or(invalid)?;
            let type_i = (version, header[0]) == (1, 0x03);
            let type_vii = (version, header[0]) == (2, 0x22);
            if type_i || type_vii {
                let block_revision = header[1] & 7;
                let descriptor_bytes = 20
                    + if type_vii {
                        usize::from((header[1] >> 4) & 7)
                    } else {
                        0
                    };
                if !data.len().is_multiple_of(descriptor_bytes) {
                    return Err(invalid);
                }
                for dtd in data.chunks_exact(descriptor_bytes) {
                    self.add_display_id_timing(dtd, block, type_vii, block_revision)?;
                }
            }
            payload = remaining;
        }
        Ok(())
    }

    fn add_display_id_timing(
        &mut self,
        data: &[u8],
        block: usize,
        type_vii: bool,
        block_revision: u8,
    ) -> Result<(), EdidError> {
        // Type I uses 10 kHz units and Type VII uses 1 kHz. Both store N−1.
        let clock = u32::from_le_bytes([data[0], data[1], data[2], 0]) + 1;
        let hsync = read_u16(data, 8);
        let vsync = read_u16(data, 16);
        let axis = |base, sync| {
            AxisTiming::from_blanking(
                u32::from(read_u16(data, base)) + 1,
                u32::from(read_u16(data, base + 2)) + 1,
                u32::from(sync & 0x7fff) + 1,
                u32::from(read_u16(data, base + 6)) + 1,
            )
            .ok_or(EdidError::InvalidTiming { block })
        };
        let flags = data[3];
        let bit7_is_ycbcr = type_vii && block_revision >= 2;
        self.push_mode(DetailedMode {
            timing: Timing {
                pixel_clock_hz: u64::from(clock) * if type_vii { 1_000 } else { 10_000 },
                horizontal: axis(4, hsync)?,
                vertical: axis(12, vsync)?,
                size_mm: self.size_mm,
                polarity: Some(SyncPolarity {
                    positive_hsync: hsync & 0x8000 != 0,
                    positive_vsync: vsync & 0x8000 != 0,
                }),
                interlaced: flags & 0x10 != 0,
                ycbcr420_only: bit7_is_ycbcr && flags & 0x80 != 0,
            },
            source: TimingSource::DisplayId,
            preferred: !bit7_is_ycbcr && flags & 0x80 != 0,
        })
    }

    fn push_mode(&mut self, mode: DetailedMode) -> Result<(), EdidError> {
        self.modes
            .try_reserve(1)
            .map_err(|_| EdidError::OutOfMemory)?;
        self.modes.push(mode);
        Ok(())
    }
}

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn checksum(bytes: &[u8]) -> u8 {
    bytes.iter().copied().fold(0, u8::wrapping_add)
}
