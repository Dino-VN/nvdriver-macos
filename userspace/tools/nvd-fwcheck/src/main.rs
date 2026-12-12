use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use nv_core::gpu::chip_arch::{BootId, ChipProfile};
use nv_core::gpu::gsp_boot::{GspFirmwareChipFamily, GspRadix3Layout, PageRun};
use nv_core::gpu::gsp_image::{
    GspFirmware, GspFwRelease, accepted_fw_versions, signature_section_name,
};
use nv_core::gpu::gsp_rpc::GspAbiVersion;
use nv_core::gpu::gsp_transport::{
    GspBootConfig, boot_payload_sizes, prepare_gsp_boot,
};
use nv_core::gpu::gsp_ucode::{FALCON_BL_TU102, bootloader_for, booters_for};

const PAGE_SIZE: u64 = 0x1000;
const CHUNK_2MIB: u64 = 0x20_0000;
const TU10X_SIGNATURE_BYTES: usize = 4096;
const EXPECTED_580_178_04_FWIMAGE_BYTES: usize = 30_469_792;
const EXPECTED_580_196_07_FWIMAGE_BYTES: usize = 30_486_176;
const EXPECTED_TU10X_RADIX3_PT_BYTES: u64 = 69_632;

/// ELF64 section header metadata extracted directly from the container for offset reporting.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ElfSectionMeta {
    index: usize,
    name: String,
    sh_type: u32,
    offset: usize,
    size: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetChip {
    Tu102,
    Tu104,
    Tu106,
    Tu116,
}

impl TargetChip {
    fn parse(s: &str) -> Result<Self, String> {
        match s.to_ascii_lowercase().as_str() {
            "tu102" => Ok(Self::Tu102),
            "tu104" => Ok(Self::Tu104),
            "tu106" => Ok(Self::Tu106),
            "tu116" => Ok(Self::Tu116),
            _ => Err(format!(
                "unsupported chip '{s}' (supported: tu102, tu104, tu106, tu116)"
            )),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Tu102 => "TU102",
            Self::Tu104 => "TU104",
            Self::Tu106 => "TU106",
            Self::Tu116 => "TU116",
        }
    }

    /// Synthetic `PMC_BOOT_42` matching `BootId::decode` in `core/nv-core/src/gpu/chip_arch.rs`.
    fn boot_id(self) -> BootId {
        let impl_id: u32 = match self {
            Self::Tu102 => 0x2,
            Self::Tu104 => 0x4,
            Self::Tu106 => 0x6,
            Self::Tu116 => 0x8,
        };
        let boot42 = (0x16u32 << 24) | (impl_id << 20);
        BootId::from_pmc_boot(boot42, boot42)
    }

    fn profile(self) -> ChipProfile {
        self.boot_id()
            .profile()
            .expect("Turing ChipProfile must exist in nv-core")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExpectedVersion {
    AnyR580,
    Exact(GspFwRelease),
}

impl ExpectedVersion {
    fn parse(s: &str) -> Result<Self, String> {
        match s {
            "any-r580" => Ok(Self::AnyR580),
            "580.178.04" => Ok(Self::Exact(GspFwRelease::V580_178_04)),
            "580.196.07" => Ok(Self::Exact(GspFwRelease::V580_196_07)),
            _ => Err(format!(
                "unsupported --expected-version '{s}' (supported: any-r580, 580.178.04, 580.196.07)"
            )),
        }
    }
}

#[derive(Debug)]
struct ValidationReport {
    file_bytes: usize,
    file_sha256: [u8; 32],
    sections: Vec<ElfSectionMeta>,
    fwversion: String,
    release: GspFwRelease,
    fwimage_offset: usize,
    fwimage_len: usize,
    fwimage_sha256: [u8; 32],
    sig_section_name: &'static str,
    sig_offset: usize,
    sig_len: usize,
    sig_sha256: [u8; 32],
    radix3: GspRadix3Layout,
    bootloader_len: usize,
    booter_load_len: usize,
    booter_unload_len: usize,
    falcon_bl_len: usize,
    wpr_meta_gsp_fw_heap_size: u64,
    wpr_meta_frts_size: u64,
}

/// Pure-Rust FIPS 180-4 SHA-256 so `nvd-fwcheck` requires zero third-party crates.
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let (blocks, remainder) = padded.as_chunks::<64>();
    debug_assert!(remainder.is_empty());
    for block in blocks {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(block[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write;
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn parse_elf_section_table(bytes: &[u8]) -> Result<Vec<ElfSectionMeta>, String> {
    if bytes.len() < 64 {
        return Err("ELF64 image shorter than 64 bytes".to_string());
    }
    let shoff = usize::try_from(u64::from_le_bytes(bytes[40..48].try_into().unwrap()))
        .map_err(|_| "e_shoff overflow".to_string())?;
    let shentsize = usize::from(u16::from_le_bytes(bytes[58..60].try_into().unwrap()));
    let shnum = usize::from(u16::from_le_bytes(bytes[60..62].try_into().unwrap()));
    let shstrndx = usize::from(u16::from_le_bytes(bytes[62..64].try_into().unwrap()));
    if shentsize != 64 || shstrndx >= shnum {
        return Err("invalid ELF64 section header table".to_string());
    }

    let str_hdr = shoff + shstrndx * 64;
    let shstr_off =
        usize::try_from(u64::from_le_bytes(bytes[str_hdr + 24..str_hdr + 32].try_into().unwrap()))
            .map_err(|_| "shstrtab offset overflow".to_string())?;
    let shstr_size =
        usize::try_from(u64::from_le_bytes(bytes[str_hdr + 32..str_hdr + 40].try_into().unwrap()))
            .map_err(|_| "shstrtab size overflow".to_string())?;
    let shstr = &bytes[shstr_off..shstr_off + shstr_size];

    let mut out = Vec::with_capacity(shnum);
    for index in 0..shnum {
        let hdr = shoff + index * 64;
        let sh_name = u32::from_le_bytes(bytes[hdr..hdr + 4].try_into().unwrap()) as usize;
        let sh_type = u32::from_le_bytes(bytes[hdr + 4..hdr + 8].try_into().unwrap());
        let offset = usize::try_from(u64::from_le_bytes(bytes[hdr + 24..hdr + 32].try_into().unwrap()))
            .map_err(|_| "section offset overflow".to_string())?;
        let size = usize::try_from(u64::from_le_bytes(bytes[hdr + 32..hdr + 40].try_into().unwrap()))
            .map_err(|_| "section size overflow".to_string())?;
        let name = if sh_name < shstr.len() {
            let tail = &shstr[sh_name..];
            let end = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
            String::from_utf8_lossy(&tail[..end]).into_owned()
        } else {
            String::new()
        };
        out.push(ElfSectionMeta {
            index,
            name,
            sh_type,
            offset,
            size,
        });
    }
    Ok(out)
}

/// Validates `bytes` as a TU10x GSP-RM ELF64 image and verifies its Radix3 geometry and
/// `core/nv-core` TU10x boot expectations.
fn validate_gsp_container(
    bytes: &[u8],
    chip: TargetChip,
    expected_version: ExpectedVersion,
) -> Result<(ValidationReport, Vec<u8>, Vec<u8>), String> {
    let fw = GspFirmware::parse(bytes)
        .map_err(|e| format!("nv_core::gpu::gsp_image::GspFirmware::parse failed: {e:?}"))?;

    let sections = parse_elf_section_table(bytes)?;
    if sections.len() != fw.section_count() {
        return Err(format!(
            "section count mismatch: table={}, GspFirmware={}",
            sections.len(),
            fw.section_count()
        ));
    }

    let raw_ver = fw
        .fwversion()
        .ok_or_else(|| "missing .fwversion section".to_string())?;
    let ver_end = raw_ver.iter().position(|&b| b == 0).unwrap_or(raw_ver.len());
    let fwversion = std::str::from_utf8(&raw_ver[..ver_end])
        .map_err(|_| ".fwversion is not valid UTF-8".to_string())?
        .to_string();

    match expected_version {
        ExpectedVersion::AnyR580 => {
            if !fw.validate_version_any(accepted_fw_versions(GspAbiVersion::R580)) {
                return Err(format!(
                    ".fwversion '{fwversion}' is not accepted by GspAbiVersion::R580 ({:?})",
                    accepted_fw_versions(GspAbiVersion::R580)
                ));
            }
        }
        ExpectedVersion::Exact(rel) => {
            if !fw.validate_version(rel.fw_version()) {
                return Err(format!(
                    ".fwversion '{fwversion}' does not match expected '{}'",
                    rel.fw_version()
                ));
            }
        }
    }

    let release = GspFwRelease::from_version_bytes(raw_ver)
        .ok_or_else(|| format!("unknown GspFwRelease for .fwversion '{fwversion}'"))?;

    let fwimage = fw
        .fwimage()
        .ok_or_else(|| "missing .fwimage section".to_string())?;
    if fwimage.is_empty() {
        return Err(".fwimage section is empty".to_string());
    }

    match release {
        GspFwRelease::V580_178_04 if fwimage.len() != EXPECTED_580_178_04_FWIMAGE_BYTES => {
            return Err(format!(
                "580.178.04 .fwimage size {} != expected {} bytes (docs/HAL-XNU-MAPPING.md)",
                fwimage.len(),
                EXPECTED_580_178_04_FWIMAGE_BYTES
            ));
        }
        GspFwRelease::V580_196_07 if fwimage.len() != EXPECTED_580_196_07_FWIMAGE_BYTES => {
            return Err(format!(
                "580.196.07 .fwimage size {} != expected {} bytes",
                fwimage.len(),
                EXPECTED_580_196_07_FWIMAGE_BYTES
            ));
        }
        _ => {}
    }

    let profile = chip.profile();
    let boot_id = chip.boot_id();
    let fw_family = GspFirmwareChipFamily::from_boot_id(&boot_id);
    let sig_section_name = signature_section_name(&profile, false)
        .ok_or_else(|| format!("no signature section name for {}", chip.name()))?;
    let sig = fw
        .signature_for(&profile, false)
        .ok_or_else(|| format!("missing {sig_section_name} section"))?;

    if sig.len() != TU10X_SIGNATURE_BYTES {
        return Err(format!(
            "{sig_section_name} size {} != expected {TU10X_SIGNATURE_BYTES} bytes",
            sig.len()
        ));
    }
    if sig.iter().all(|&b| b == 0) {
        return Err(format!("{sig_section_name} is all zeros"));
    }

    // Cross-check section table offsets against GspFirmware borrowed slices.
    let fwimage_meta = sections
        .iter()
        .find(|s| s.name == ".fwimage")
        .ok_or_else(|| "missing .fwimage in section header table".to_string())?;
    let sig_meta = sections
        .iter()
        .find(|s| s.name == sig_section_name)
        .ok_or_else(|| format!("missing {sig_section_name} in section header table"))?;
    let fwimage_offset = fwimage_meta.offset;
    let sig_offset = sig_meta.offset;
    if fwimage_meta.size != fwimage.len() || sig_meta.size != sig.len() {
        return Err("ELF section table sizes disagree with GspFirmware".to_string());
    }

    // Compute and verify Radix3 geometry against core/nv-core.
    let radix3 = GspRadix3Layout::compute(fwimage.len() as u64)
        .ok_or_else(|| "GspRadix3Layout::compute returned None".to_string())?;

    if radix3.lvl0_pages != 1 {
        return Err(format!("expected lvl0_pages == 1, got {}", radix3.lvl0_pages));
    }
    if radix3.lvl1_pages != 1 {
        return Err(format!("expected lvl1_pages == 1, got {}", radix3.lvl1_pages));
    }
    if radix3.lvl2_pages != 15 || radix3.pt_bytes != EXPECTED_TU10X_RADIX3_PT_BYTES {
        return Err(format!(
            "TU10x Radix3 PT mismatch: lvl2_pages={} pt_bytes={} (expected 15 / {EXPECTED_TU10X_RADIX3_PT_BYTES})",
            radix3.lvl2_pages, radix3.pt_bytes
        ));
    }
    if radix3.total_bytes() != radix3.pt_bytes + radix3.num_pages * PAGE_SIZE {
        return Err("Radix3 total_bytes invariant failed".to_string());
    }

    // Verify Radix3 page table construction over 2 MiB DMA runs (matching Linux/XNU chunking).
    verify_radix3_page_tables(&radix3)?;

    // Cross-check nv-core boot_payload_sizes and prepare_gsp_boot for TU106 (6 GiB RTX 2060 VRAM).
    let payload_sizes = boot_payload_sizes(bytes, boot_id, false, GspAbiVersion::R580)
        .map_err(|st| format!("nv_core::gpu::gsp_transport::boot_payload_sizes failed: {st:?}"))?;
    if payload_sizes.fwimage_bytes != fwimage.len() as u64
        || payload_sizes.radix3_total_bytes != radix3.total_bytes()
        || payload_sizes.signature_bytes != sig.len() as u64
    {
        return Err("boot_payload_sizes disagrees with local Radix3/section sizes".to_string());
    }

    let bootloader = bootloader_for(fw_family)
        .ok_or_else(|| format!("missing embedded bootloader in nv-core for {fw_family:?}"))?;
    let (booter_load, booter_unload) = booters_for(fw_family, release)
        .ok_or_else(|| format!("missing embedded SEC2 booters in nv-core for {fw_family:?} {release:?}"))?;

    let boot_cfg = GspBootConfig {
        boot_id,
        fb_size: 6 * 1024 * 1024 * 1024, // RTX 2060 6 GiB
        wpr_meta_dma: 0x1_0000_0000,
        radix3_elf_dma: 0x1_1000_0000,
        bootloader_dma: 0x1_0100_0000,
        bootloader_size: bootloader.image.len() as u64,
        signature_dma: 0x1_0200_0000,
        crash_report_dma: 0x1_0300_0000,
        crash_report_size: 0x1000,
        ring_pages: 32,
        max_poll_iters: 1000,
        confidential_compute: false,
    };
    let mut wpr_meta = nv_core::gpu::gsp_boot::GspFwWprMeta::zeroed();
    let plan = prepare_gsp_boot(bytes, &boot_cfg, &mut wpr_meta, GspAbiVersion::R580)
        .map_err(|st| format!("nv_core::gpu::gsp_transport::prepare_gsp_boot failed: {st:?}"))?;
    if plan.radix3 != radix3 || wpr_meta.size_of_radix3_elf != fwimage.len() as u64 {
        return Err("prepare_gsp_boot plan/WprMeta mismatch".to_string());
    }

    let report = ValidationReport {
        file_bytes: bytes.len(),
        file_sha256: sha256(bytes),
        sections,
        fwversion,
        release,
        fwimage_offset,
        fwimage_len: fwimage.len(),
        fwimage_sha256: sha256(fwimage),
        sig_section_name,
        sig_offset,
        sig_len: sig.len(),
        sig_sha256: sha256(sig),
        radix3,
        bootloader_len: bootloader.image.len(),
        booter_load_len: booter_load.len(),
        booter_unload_len: booter_unload.len(),
        falcon_bl_len: FALCON_BL_TU102.len(),
        wpr_meta_gsp_fw_heap_size: wpr_meta.gsp_fw_heap_size,
        wpr_meta_frts_size: wpr_meta.frts_size,
    };
    Ok((report, fwimage.to_vec(), sig.to_vec()))
}

/// Builds Radix3 level 0/1/2 tables over synthetic non-contiguous 2 MiB `PageRun`s
/// and verifies every single L0, L1, L2 PTE and zero-padding tail entry.
fn verify_radix3_page_tables(layout: &GspRadix3Layout) -> Result<(), String> {
    let pte_base_dma: u64 = 0x0000_0002_0000_0000;
    let total_data_bytes = layout.num_pages * PAGE_SIZE;

    let mut runs = Vec::new();
    let mut remaining = total_data_bytes;
    let mut run_dma = 0x0000_0004_0000_0000u64;
    while remaining > 0 {
        let len = remaining.min(CHUNK_2MIB);
        runs.push(PageRun::new(run_dma, len));
        remaining -= len;
        // Leave non-contiguous gaps between 2 MiB runs to exercise scattered PTE lookup.
        run_dma += CHUNK_2MIB + 0x10_0000;
    }

    let mut pt = vec![0xffu8; layout.pt_bytes as usize];
    layout
        .build_page_tables(&mut pt, pte_base_dma, &runs)
        .ok_or_else(|| "GspRadix3Layout::build_page_tables failed".to_string())?;

    let read_pte = |buf: &[u8], idx: usize| -> u64 {
        u64::from_le_bytes(buf[idx * 8..idx * 8 + 8].try_into().unwrap())
    };

    // Level 0 (1 page): maps lvl1_pages entries to lvl1_offset().
    let l0 = &pt[0..0x1000];
    for i in 0..layout.lvl1_pages as usize {
        let expected = pte_base_dma + layout.lvl1_offset() + (i as u64) * PAGE_SIZE;
        if read_pte(l0, i) != expected {
            return Err(format!("L0[{i}] mismatch"));
        }
    }
    for i in (layout.lvl1_pages as usize)..512 {
        if read_pte(l0, i) != 0 {
            return Err(format!("L0[{i}] tail not zero"));
        }
    }

    // Level 1 (1 page): maps lvl2_pages entries to lvl2_offset().
    let l1_off = layout.lvl1_offset() as usize;
    let l1 = &pt[l1_off..l1_off + 0x1000];
    for i in 0..layout.lvl2_pages as usize {
        let expected = pte_base_dma + layout.lvl2_offset() + (i as u64) * PAGE_SIZE;
        if read_pte(l1, i) != expected {
            return Err(format!("L1[{i}] mismatch"));
        }
    }
    for i in (layout.lvl2_pages as usize)..512 {
        if read_pte(l1, i) != 0 {
            return Err(format!("L1[{i}] tail not zero"));
        }
    }

    // Level 2 (15 pages): maps num_pages entries to scattered 2 MiB PageRuns.
    let l2_base = layout.lvl2_offset() as usize;
    let mut page_idx = 0u64;
    for p in 0..layout.lvl2_pages as usize {
        let page_slice = &pt[l2_base + p * 0x1000..l2_base + (p + 1) * 0x1000];
        for slot in 0..512usize {
            let entry = read_pte(page_slice, slot);
            if page_idx < layout.num_pages {
                let run_idx = (page_idx / (CHUNK_2MIB / PAGE_SIZE)) as usize;
                let within = page_idx % (CHUNK_2MIB / PAGE_SIZE);
                let expected = runs[run_idx].dma + within * PAGE_SIZE;
                if entry != expected {
                    return Err(format!(
                        "L2[page={p}, slot={slot}] (data page {page_idx}) = {entry:#x}, expected {expected:#x}"
                    ));
                }
                page_idx += 1;
            } else if entry != 0 {
                return Err(format!("L2[page={p}, slot={slot}] tail not zero"));
            }
        }
    }
    Ok(())
}

fn default_firmware_path() -> PathBuf {
    let base = env::var_os("NVD_BUILD")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = env::var_os("HOME").expect("HOME not set");
            PathBuf::from(home).join("nvd-build")
        });
    base.join("firmware").join("gsp_tu10x.bin")
}

struct CliArgs {
    path: PathBuf,
    chip: TargetChip,
    expected_version: ExpectedVersion,
    extract_dir: Option<PathBuf>,
}

fn parse_args() -> Result<CliArgs, String> {
    let mut path: Option<PathBuf> = None;
    let mut chip = TargetChip::Tu106;
    let mut expected_version = ExpectedVersion::AnyR580;
    let mut extract_dir: Option<PathBuf> = None;

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: nvd-fwcheck [--chip tu106|tu102|tu104|tu116] [--expected-version any-r580|580.178.04|580.196.07] [--extract-dir DIR] [PATH]"
                );
                std::process::exit(0);
            }
            "--chip" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--chip requires an argument".to_string())?;
                chip = TargetChip::parse(&val)?;
            }
            "--expected-version" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--expected-version requires an argument".to_string())?;
                expected_version = ExpectedVersion::parse(&val)?;
            }
            "--extract-dir" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--extract-dir requires an argument".to_string())?;
                extract_dir = Some(PathBuf::from(val));
            }
            s if s.starts_with('-') => {
                return Err(format!("unknown option '{s}'"));
            }
            s => {
                if path.is_some() {
                    return Err(format!("unexpected extra positional argument '{s}'"));
                }
                path = Some(PathBuf::from(s));
            }
        }
    }

    Ok(CliArgs {
        path: path.unwrap_or_else(default_firmware_path),
        chip,
        expected_version,
        extract_dir,
    })
}

fn write_extracted(
    dir: &Path,
    fwversion: &str,
    fwimage: &[u8],
    sig_name: &str,
    sig: &[u8],
) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("create extract dir {}: {e}", dir.display()))?;
    fs::write(dir.join("fwversion.txt"), format!("{fwversion}\n"))
        .map_err(|e| format!("write fwversion.txt: {e}"))?;
    fs::write(dir.join("fwimage.bin"), fwimage)
        .map_err(|e| format!("write fwimage.bin: {e}"))?;
    let sig_file = sig_name.trim_start_matches('.');
    fs::write(dir.join(format!("{sig_file}.bin")), sig)
        .map_err(|e| format!("write {sig_file}.bin: {e}"))?;
    Ok(())
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };

    let bytes = match fs::read(&args.path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("error: failed to read {}: {e}", args.path.display());
            return ExitCode::FAILURE;
        }
    };

    let (report, fwimage, sig) =
        match validate_gsp_container(&bytes, args.chip, args.expected_version) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("FAIL ({}): {e}", args.path.display());
                return ExitCode::FAILURE;
            }
        };

    if let Some(dir) = &args.extract_dir
        && let Err(e) = write_extracted(
            dir,
            &report.fwversion,
            &fwimage,
            report.sig_section_name,
            &sig,
        )
    {
        eprintln!("error: {e}");
        return ExitCode::FAILURE;
    }

    println!("nvd-fwcheck: PASS ({})", args.path.display());
    println!("  target chip:       {} (arch=0x16, family={:?})", args.chip.name(), args.chip.profile().family);
    println!("  container size:    {} bytes ({:#x})", report.file_bytes, report.file_bytes);
    println!("  container sha256:  {}", hex(&report.file_sha256));
    println!("  .fwversion:        {} ({:?})", report.fwversion, report.release);
    println!(
        "  .fwimage:          off={:#x}, size={} bytes ({:#x}), sha256={}",
        report.fwimage_offset,
        report.fwimage_len,
        report.fwimage_len,
        hex(&report.fwimage_sha256)
    );
    println!(
        "  {:<18} off={:#x}, size={} bytes ({:#x}), sha256={}",
        format!("{}:", report.sig_section_name),
        report.sig_offset,
        report.sig_len,
        report.sig_len,
        hex(&report.sig_sha256)
    );
    println!("  Radix3 geometry:");
    println!(
        "    num_pages  = {} ({} bytes; tail padding {} bytes)",
        report.radix3.num_pages,
        report.radix3.num_pages * PAGE_SIZE,
        report.radix3.num_pages * PAGE_SIZE - report.fwimage_len as u64
    );
    println!(
        "    lvl0_pages = {} (off={:#x})",
        report.radix3.lvl0_pages,
        report.radix3.level_offset(0)
    );
    println!(
        "    lvl1_pages = {} (off={:#x})",
        report.radix3.lvl1_pages,
        report.radix3.lvl1_offset()
    );
    println!(
        "    lvl2_pages = {} (off={:#x})",
        report.radix3.lvl2_pages,
        report.radix3.lvl2_offset()
    );
    println!(
        "    pt_bytes   = {} ({} x 4 KiB pages, data_off={:#x})",
        report.radix3.pt_bytes,
        report.radix3.pt_bytes / PAGE_SIZE,
        report.radix3.data_offset()
    );
    println!(
        "    total_bytes= {} ({:#x})",
        report.radix3.total_bytes(),
        report.radix3.total_bytes()
    );
    println!("  nv-core TU10x embedded companions ({}):", report.fwversion);
    println!("    gsp_rm_boot_tu10x: {} bytes", report.bootloader_len);
    println!("    booter_load_tu102: {} bytes", report.booter_load_len);
    println!("    booter_unload_tu102: {} bytes", report.booter_unload_len);
    println!("    falcon_bl_tu102:   {} bytes", report.falcon_bl_len);
    println!(
        "    WPR2 6GiB preview: frts_size={:#x}, gsp_fw_heap_size={:#x}",
        report.wpr_meta_frts_size, report.wpr_meta_gsp_fw_heap_size
    );
    println!("  ELF64 sections ({}):", report.sections.len());
    for s in &report.sections {
        println!(
            "    [{:2}] {:<20} type={:<2} off={:#10x} size={:>10} ({:#x})",
            s.index,
            if s.name.is_empty() { "<null>" } else { &s.name },
            s.sh_type,
            s.offset,
            s.size,
            s.size
        );
    }
    if let Some(dir) = &args.extract_dir {
        println!("  extracted sections to: {}", dir.display());
    }

    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_synthetic_tu10x_elf(version: &str, fwimage: &[u8], sig: Option<&[u8]>) -> Vec<u8> {
        let mut shstrtab = Vec::new();
        shstrtab.push(0);
        let push_name = |tab: &mut Vec<u8>, name: &str| -> u32 {
            let off = tab.len() as u32;
            tab.extend_from_slice(name.as_bytes());
            tab.push(0);
            off
        };

        let n_img = push_name(&mut shstrtab, ".fwimage");
        let n_ver = push_name(&mut shstrtab, ".fwversion");
        let n_sig = sig.map(|_| push_name(&mut shstrtab, ".fwsignature_tu10x"));
        let n_str = push_name(&mut shstrtab, ".shstrtab");

        let mut buf = vec![0u8; 64];
        buf[0..4].copy_from_slice(b"\x7fELF");
        buf[4] = 2; // ELFCLASS64
        buf[5] = 1; // ELFDATA2LSB
        buf[6] = 1; // EV_CURRENT

        let off_img = buf.len();
        buf.extend_from_slice(fwimage);

        let off_ver = buf.len();
        buf.extend_from_slice(version.as_bytes());
        buf.push(0);

        let off_sig = sig.map(|s| {
            let o = buf.len();
            buf.extend_from_slice(s);
            o
        });

        let off_str = buf.len();
        buf.extend_from_slice(&shstrtab);

        let shoff = buf.len();
        let shnum: u16 = if sig.is_some() { 5 } else { 4 };
        let shstrndx = shnum - 1;
        buf[40..48].copy_from_slice(&(shoff as u64).to_le_bytes());
        buf[58..60].copy_from_slice(&64u16.to_le_bytes());
        buf[60..62].copy_from_slice(&shnum.to_le_bytes());
        buf[62..64].copy_from_slice(&shstrndx.to_le_bytes());

        let push_shdr = |out: &mut Vec<u8>, name_off: u32, sh_type: u32, off: usize, sz: usize| {
            let mut h = [0u8; 64];
            h[0..4].copy_from_slice(&name_off.to_le_bytes());
            h[4..8].copy_from_slice(&sh_type.to_le_bytes());
            h[24..32].copy_from_slice(&(off as u64).to_le_bytes());
            h[32..40].copy_from_slice(&(sz as u64).to_le_bytes());
            out.extend_from_slice(&h);
        };

        push_shdr(&mut buf, 0, 0, 0, 0);
        push_shdr(&mut buf, n_img, 1, off_img, fwimage.len());
        push_shdr(&mut buf, n_ver, 1, off_ver, version.len() + 1);
        if let (Some(name_off), Some(o), Some(s)) = (n_sig, off_sig, sig) {
            push_shdr(&mut buf, name_off, 1, o, s.len());
        }
        push_shdr(&mut buf, n_str, 3, off_str, shstrtab.len());
        buf
    }

    #[test]
    fn sha256_nist_vectors() {
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn validates_synthetic_580_178_04_tu106_geometry() {
        let fwimage = vec![0x5au8; EXPECTED_580_178_04_FWIMAGE_BYTES];
        let sig = vec![0xa5u8; TU10X_SIGNATURE_BYTES];
        let elf = build_synthetic_tu10x_elf("580.178.04", &fwimage, Some(&sig));

        let (report, extracted_img, extracted_sig) =
            validate_gsp_container(&elf, TargetChip::Tu106, ExpectedVersion::Exact(GspFwRelease::V580_178_04))
                .expect("synthetic 580.178.04 image should validate");

        assert_eq!(report.fwversion, "580.178.04");
        assert_eq!(report.sig_section_name, ".fwsignature_tu10x");
        assert_eq!(report.fwimage_len, 30_469_792);
        assert_eq!(report.sig_len, 4096);
        assert_eq!(report.radix3.num_pages, 7439);
        assert_eq!(report.radix3.lvl0_pages, 1);
        assert_eq!(report.radix3.lvl1_pages, 1);
        assert_eq!(report.radix3.lvl2_pages, 15);
        assert_eq!(report.radix3.pt_bytes, 69_632);
        assert_eq!(report.radix3.total_bytes(), 30_539_776);
        assert_eq!(report.bootloader_len, 4096);
        assert_eq!(report.booter_load_len, 59_272);
        assert_eq!(report.booter_unload_len, 39_304);
        assert_eq!(report.falcon_bl_len, 768);
        assert_eq!(extracted_img.len(), EXPECTED_580_178_04_FWIMAGE_BYTES);
        assert_eq!(extracted_sig, sig);
    }

    #[test]
    fn validates_synthetic_580_196_07_tu106_geometry() {
        let fwimage = vec![0x3cu8; EXPECTED_580_196_07_FWIMAGE_BYTES];
        let sig = vec![0x55u8; TU10X_SIGNATURE_BYTES];
        let elf = build_synthetic_tu10x_elf("580.196.07", &fwimage, Some(&sig));

        let (report, _, _) =
            validate_gsp_container(&elf, TargetChip::Tu106, ExpectedVersion::AnyR580)
                .expect("synthetic 580.196.07 image should validate");

        assert_eq!(report.fwversion, "580.196.07");
        assert_eq!(report.radix3.num_pages, 7443);
        assert_eq!(report.radix3.lvl0_pages, 1);
        assert_eq!(report.radix3.lvl1_pages, 1);
        assert_eq!(report.radix3.lvl2_pages, 15);
        assert_eq!(report.radix3.pt_bytes, 69_632);
        assert_eq!(report.radix3.total_bytes(), 30_556_160);
        assert_eq!(report.booter_load_len, 59_784);
        assert_eq!(report.booter_unload_len, 40_328);
    }

    #[test]
    fn rejects_bad_version_missing_sig_or_zero_sig() {
        let fwimage = vec![0x11u8; EXPECTED_580_178_04_FWIMAGE_BYTES];
        let sig = vec![0x22u8; TU10X_SIGNATURE_BYTES];

        let bad_ver = build_synthetic_tu10x_elf("620.70.06", &fwimage, Some(&sig));
        assert!(validate_gsp_container(&bad_ver, TargetChip::Tu106, ExpectedVersion::AnyR580).is_err());

        let no_sig = build_synthetic_tu10x_elf("580.178.04", &fwimage, None);
        assert!(validate_gsp_container(&no_sig, TargetChip::Tu106, ExpectedVersion::AnyR580).is_err());

        let zero_sig = build_synthetic_tu10x_elf("580.178.04", &fwimage, Some(&vec![0u8; TU10X_SIGNATURE_BYTES]));
        assert!(validate_gsp_container(&zero_sig, TargetChip::Tu106, ExpectedVersion::AnyR580).is_err());

        let bad_size = build_synthetic_tu10x_elf("580.178.04", &vec![0x11u8; 4096], Some(&sig));
        assert!(validate_gsp_container(&bad_size, TargetChip::Tu106, ExpectedVersion::AnyR580).is_err());
    }
}
