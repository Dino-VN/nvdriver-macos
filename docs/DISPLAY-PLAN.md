# Display & WindowServer Bring-Up Plan (TU106 / macOS 26 Tahoe)

Target GPU: **NVIDIA GeForce RTX 2060 (TU106, Turing, GSP-RM, PCI `10de:1f08`)** — the sole display adapter on this machine (no iGPU), driving a **1920x1080@240 Hz DisplayPort** monitor.
Target OS: **Intel/Hackintosh macOS 26 (Tahoe, `x86_64`)** running `WindowServer` (`SkyLight`) on `NVDCore.kext` + `nv-xnu` + `core/nv-core`.

> **Convention**: Claims backed directly by inspected source or headers carry `file:line` citations. Inferences about closed-firmware internals or untested macOS 26 runtime behavior are marked `[Inference]` or `[Unverified]`. Paths under `core/` and `reference/` are relative to `/Volumes/Data/Projects/nvdriver-macos`; Apple paths refer to Xcode's `MacOSX.sdk` or `/System/Library/Extensions`.

---

## 1. Display Architecture on Turing with GSP-RM (`nvdriver` & `nvdriver-core`)

### 1.1 Turing (`TU10x`) RM Display Classes and Capabilities

Turing uses **NVDisplay v3.0 / NvDisplay** (`is_nvdisplay: true`) rather than legacy EVO (`core/nv-core/src/gpu/display.rs:115-130`). Display presence is gated by `NV_FUSE_STATUS_OPT_DISPLAY` at BAR0 `0x21c04` (pre-Ampere `_nv030374rm`: enabled when `(val & 1) == 0`; `core/nv-core/src/gpu/display.rs:17,236,254`).

TU10x architecture profile & channel limits (`core/nv-core/src/gpu/display.rs:117-131`):
- Limits: **4 heads**, **4 SORs**, **8 windows**, **0 PIORs**, `is_nvdisplay = true`.
- Class table (`core/nv-core/src/gpu/display.rs:118-127`, `core/nv-core/src/gpu/display_channels.rs:34-272`):

| Role | Class ID | NV Name | Channel / Aperture | Notes |
| --- | --- | --- | --- | --- |
| Display Common | `0x0073` | `NV04_DISPLAY_COMMON` | RM control object | Allocated per client/subdevice (`display_channels.rs:34`) |
| Display Root | `0xc570` | `NVC570_DISPLAY` | Engine root (`DISP`) | Parent of display channels (`display.rs:119`) |
| SF User | `0xc371` | `NVC371_DISP_SF_USER` | BAR0 `0x6f0000` (4 KiB) | Volta class reused on Turing (`display.rs:120`) |
| Capabilities | `0xc573` | `DispCapabilities` | RM query object | (`display.rs:121`) |
| Core Channel (DMA) | `0xc57d` | `NVC57D_CORE_CHANNEL_DMA` | Ch `0`, BAR0 `0x680000`, `0x10000` span | Mode/head/SOR/head-timing methods (`display_channels.rs:110-124`) |
| Window Channel (DMA) | `0xc57e` | `NVC57E_WINDOW_CHANNEL_DMA` | Ch `1 + w` (`w = 0..7`), BAR0 `0x690000 + w*0x1000` | Surface/flip/size/LUT (`display_channels.rs:126-140`) |
| Window Imm (DMA) | `0xc57b` | `NVC57B_WINDOW_IMM_CHANNEL_DMA` | Ch `0x21 + w`, BAR0 `0x6b0000 + w*0x1000` | Low-latency window updates (`display_channels.rs:142-155`) |
| Cursor Imm (PIO) | `0xc57a` | `NVC57A_CURSOR_IMM_CHANNEL_PIO` | Ch `0x49 + h` (`h = 0..3`), BAR0 `0x6d8000 + h*0x1000` | PIO cursor XY (`+0x208`/`+0x200` on NVDisplay) (`display_channels.rs:157-170`, `nvidia_rs_modeset.c:3159-3192`) |

### 1.2 Split of Responsibilities: GSP-RM vs. Host Kernel Driver

In the GSP-RM architecture implemented in `reference/nvdriver`:

1. **GSP-RM firmware (`gsp_tu10x.bin` on Turing) handles**:
   - Connector discovery, DCB/VBIOS parsing, DPCD / I2C-over-AUX / DDC EDID reads, display-port topology & link training, SOR crossbar routing, pixel clocks/PLLs, and display power/flush state via `0x0073` (`NV04_DISPLAY_COMMON`) and `0x5070` controls (`reference/nvdriver/kernel-open/nvidia-modeset/nvidia_rs_modeset.c:1032-1350,2470-2620`):
     - `0x00730102` `GET_SUPPORTED_DISPLAYS`, `0x00730107` `GET_CONNECT_STATE`, `0x00730108` `GET_EDID_BUFFER`, `0x0073011e` `GET_DISPLAY_PROPERTIES`
     - `0x00730240` `GET_OR_CONFIG`, `0x00730250` `DP_CONTROL` (link training / DP config), `0x00730245` `SET_DP_AUDIO_MUTABLE_STATE`, `0x0073028b`, `0x00730295`
     - `0x00731140`, `0x00731152`, `0x00731343`, `0x00731369` (modeset / head-SOR assignment / pre-post modeset supervisors)
     - `0x50700457` `SET_SOR_FLUSH_MODE` (`nvidia_rs_modeset.c:1167`)
   - Object allocation validation for `0xc570`, `0xc371`, `0xc57d`, `0xc57e`, `0xc57a` via `GSP_RM_ALLOC` (`reference/nvdriver/src/nvidia/kernel/gsp_route.rs:5187-5586`).
   - Display instance memory registration & channel pushbuffer DMA binding inside GSP via internal RPCs `0x2080_0a49` (registers the 64 KiB VRAM `disp_instmem_pa` allocated by host) and `0x2080_0a58` (programs the channel pushbuffer PA prior to forwarding `GSP_RM_ALLOC` for DMA channels) (`gsp_route.rs:5187-5586`).
   - Hotplug / supervisor asynchronous notifications posted via `NV_VGPU_MSG_EVENT_POST_EVENT` (`0x1003`) (`reference/nvdriver/src/nvidia/kernel/ga10x_gsp.rs:2272-2306`, `ga10x_events.rs`).

2. **Host kernel driver handles**:
   - **Display Instance Memory (64 KiB contiguous VRAM)**: Host allocates & zeroes `disp_instmem_pa` (`0x1_0000` bytes) during GA10x/TU10x GSP bring-up (`ga10x.rs:1303-1344`, layout: `[0..0x2000)` 1024-bucket hash table, `[0x2000..0x10000)` descriptors at `ga10x.rs:260-261`) and sends `0x2080_0a49` to GSP (`ga10x.rs:1330-1340`).
   - **100% host-side `NV01_CONTEXT_DMA` (`0x0002`)** (`gsp_route.rs:2871-2874,5611-5920,7481-7485`): Host binds/unbinds Context DMAs directly into `disp_instmem_pa` (5-dword descriptors + hash table entries) and pulses `NV_UFLUSH_FB_FLUSH` (`0x70000`, `ga10x_mem.rs:277-289`).
     - **Contiguity constraint**: ISO ContextDMAs for scanout surfaces require physically contiguous VRAM or contiguous coherent system DMA (`scatter_id != 0` is rejected at `gsp_route.rs:5680-5700`).
   - **Pushbuffer rings & PIO**: Host allocates 4 KiB DMA pushbuffer rings (`0x0081` + `0x0002`), writes NVDisplay `PushBuf` methods (`core/nv-core/src/gpu/nvdisp_pushbuf.rs`, `nvidia_rs_modeset.c:2800-3150`), polls BAR0 `GET` (`+0x04`), writes BAR0 `PUT` (`+0x00`), and writes PIO cursor coordinates directly to `0x6d8000 + h*0x1000` (`nvidia_rs_modeset.c:3159-3192`).
   - **Low-latency VBLANK & channel IRQ servicing**: Handled locklessly in host IRQ/DPC paths via BAR0 `NV_PDISP_FE_*` registers (`ga10x_events.rs:198-224,941-969`):
     - `0x611800 + 4*h`: `NV_PDISP_FE_EVT_STAT_HEAD_TIMING(h)` (W1C)
     - `0x611c00 + 4*h`: `NV_PDISP_FE_RM_INTR_STAT_HEAD_TIMING(h)` (bit 1 `0x2` = `LAST_DATA` VBLANK, bit 2 `0x4` = `RG_VBLANK`)
     - `0x611d80 + 4*h`: `NV_PDISP_FE_EVT_EN_HEAD_TIMING(h)` (`kheadWriteVblankIntrEnable_KERNEL_v04_00`)
     - `0x611c30`: `NV_PDISP_FE_EVT_DISPATCH` (bit 8 `AWAKEN`, bit 9 `WIN_SEM`), `0x611858/5c/68` (awaken/sem status), `0x611a00` (`NV_PDISP_FE_EVT_EN_OTHER` bit 26 `WIN_SEM`).
     - **Important discrepancy in `core/`**: `core/nv-core/src/gpu/display_kms.rs:15-19` lists `NV_PDISP_FE_EVT_EN_HEAD_TIMING_BASE = 0x0061_1a00` and bit `0` (`1 << 0`), whereas live-verified `ga10x_events.rs:204-220` (citing 580.178.04 `nv-kernel.o_binary`) uses `0x611d80 + 4*head` and bit `1` (`0x2` = `LAST_DATA`). `ga10x_events.rs` must be treated as authoritative until verified on TU106 hardware (`[Unverified on TU106]`).

### 1.3 What `nvdriver` & `core/` Already Implement vs. Stub (~25% Turing Status)

- `reference/nvdriver/README.md` & `reference/nvdriver/docs/display-engine-progress.md:1-137`:
  - **Implemented & live-verified on Ampere (GA102)**: Full `nvidia_rs_modeset.c` + `nvidia_rs_drm.c` + `gsp_route.rs` + `ga10x_events.rs` pipeline — EDID probe via `0x00730108`, DP link training via `0x00730250`, Core (`0xc67d` / `0xc57d`) + Window (`0xc67e` / `0xc57e`) + Cursor PIO (`0xc67a` / `0xc57a`) pushbuffers, `0x0002` ContextDMA in `disp_instmem_pa`, `PRE_MODESET`/`POST_MODESET`, hardware vblank IRQs.
  - **Turing display status ("~25%, offline only")**:
    - `display_model.rs:1-495`, `display_channels.rs`, `display_maps.rs:1-504`, `nvdisp_pushbuf.rs:1-1050` model `0xc570`/`0xc57d`/`0xc57e`/`0xc57b`/`0xc57a` and pushbuffer encoding with unit tests, and `core/nv-core/src/gpu/dp_aux.rs:1-273` + `display_kms.rs:1-240` implement offline register/I2C-EDID helpers.
    - **Not yet tested on live Turing hardware**: `nvidia_rs_modeset.c:2884-2980` switches on `is_c67d` (`core_channel_class == 0xc67d`, leaving Turing `0xc57d` on the `C3`/`C5` path), and sets linear `WIN_SET_STORAGE` format `0x10` for Turing (`0xc57e`, `nvidia_rs_modeset.c:3065-3066`), neither of which has been run on a physical TU106 in CI (`display-engine-progress.md`).
    - `nvidia_rs_modeset.c` also still includes a `virtual_display=true` fallback and timer-driven `kms_vblank_work_fn` alongside hardware IRQ vblanking.
- **Current `nvdriver-macos` state (`kernel/`)**:
  - Milestone M0 only: `kernel/kext/NVDCore/NVDCore.cpp:55-97` reads PCI config space and calls `nvd_rust_init` (`kernel/nv-xnu/src/lib.rs:79-174`), logging `nv_core::hardware` chip admission and `0x1f08` TU106 chip profile. Zero BAR mapping, no GSP boot, no RM API, and no `IOFramebuffer` yet.

### 1.4 Minimum Sequence to Light Up One DP Head with a Linear VRAM Framebuffer and Flip It

Based on `nvidia_rs_modeset.c` + `gsp_route.rs`:
1. **Allocate `0x0073` (`NV04_DISPLAY_COMMON`) & `0xc570` (`NVC570_DISPLAY`)** under the subdevice (`0x2080`), plus `0xc371` (`DISP_SF_USER`).
2. **Discover connector & EDID**: `0x00730102` (supported display mask) -> `0x00730107` (connected display ID, confirm DP) -> `0x00730108` (read 128/256-byte EDID) -> `0x0073011e` / `0x00730240` (identify SOR index and protocol).
3. **Train DisplayPort link**: `0x00730250` (`DP_CONTROL`) with link rate / lane count from DPCD/EDID (e.g., HBR2/HBR3 for 1920x1080@240 Hz).
4. **Allocate Core (`0xc57d`) and Window (`0xc57e`, e.g. window `0` bound to head `0`)**:
   - Allocate 4 KiB DMA pushbuffer in sysmem/VRAM for each; call `0x2080_0a58` before `GSP_RM_ALLOC` so GSP programs channel pushbuffer PA (`gsp_route.rs:5187-5586`), and map BAR0 doorbells (`0x680000` core, `0x690000` win0).
   - Host creates `0x0002` `ContextDma` entries inside `disp_instmem_pa` for each pushbuffer and for the scanout VRAM `PhysMem` (`gsp_route.rs:5611-5920`).
5. **Core (`0xc57d`) programming (`nvidia_rs_modeset.c:2800-3020`, `nvdisp_pushbuf.rs`)**:
   - The reference calls `DFP_ASSIGN_SOR` (`0x00731152`) and queries the output protocol. It brackets DP training (`DP_CTRL`, `0x00731343`) with SOR flush (`0x50700457`).
   - Push `0xc57d` methods for head `h`: `HEAD_SET_RASTER_SIZE`, `HEAD_SET_RASTER_SYNC_END`, `HEAD_SET_RASTER_BLANK_END`, `HEAD_SET_RASTER_BLANK_START`, `HEAD_SET_PIXEL_CLOCK_FREQUENCY`, `HEAD_SET_VIEWPORT_SIZE_IN/OUT`, `SOR_SET_CONTROL` (attach SOR to `headmask`), `WINDOW_SET_CONTROL` (`OWNER = head h`), and `CORE::UPDATE`. Advance `PUT` (`0x680000`).
6. **Window (`0xc57e`) flip**:
   - Allocate contiguous VRAM surface (`fb_offset` + `stride * height`, pitch aligned per NVDisplay requirements, `A8R8G8B8` / `X8R8G8B8`), map via BAR1 for CPU writes (or `WindowServer`), bind `ContextDma` handle into `disp_instmem_pa`.
   - Push `0xc57e` methods: `WIN_SET_SURFACE_SIZE`, `WIN_SET_STORAGE` (`0x10` linear on Turing), `WIN_SET_PARAMS` (format), `WIN_SET_SIZE_IN/OUT`, `WIN_SET_POINT_IN/OUT`, `WIN_SET_CONTEXT_DMA_ISO`, `WIN_SET_OFFSET`, `WIN_UPDATE`, then write `WIN0_PUT` (`0x690000`).
7. **Enable VBLANK**: Write `0x611800 + 4*h` (clear) and `0x611d80 + 4*h` bit `1` (`0x2`, `LAST_DATA`) (`ga10x_events.rs:941-969`).

---

## 2. Firmware Framebuffer Handoff (`EFI GOP` / `PE_Video`)

### 2.1 How macOS & Linux Expose the Firmware Framebuffer

- **macOS (`x86_64`)**: The EFI bootloader passes `boot_args->Video` (`struct Boot_Video`, `Kernel.framework/Headers/pexpert/i386/boot.h:93-104`) containing `v_baseAddr` (physical PCI address), `v_width`, `v_height`, `v_depth`, `v_rowBytes`, and `v_display`. XNU stores this in `PE_state.video` (`struct PE_Video`, `pexpert/pexpert.h:222-279`) and exposes it to drivers via `getPlatform()->getConsoleInfo(&peVideo)` (`IOKit/IOPlatformExpert.h:262`).
  - Typical EFI GOP location on NVIDIA Turing: `v_baseAddr == BAR1_phys + 0x0` (or at most within the first 16 MiB), matching the Linux console heuristic `NV_IS_CONSOLE_MAPPED` (`reference/nvdriver/kernel-open/nvidia/rmapi_node.c:9031-9036`: `bar1_start` or `bar3_start + 0x1000000`).
- **How `nvdriver` Linux handles `efifb` / `simpledrm`**:
  1. `pci_adapter.c:574-577,644-649` refuses ReBAR resize (`pci_resize_resource`) and refuses toggling `PCI_COMMAND_MEMORY` while `efifb`/`simpledrm` owns BAR1/BAR3 resources.
  2. `rmapi_node.c:9038-9083` marks the GPU as `PDB_PROP_GPU_PRIMARY_DEVICE` (`BOOT_MASTER`), and `ga10x_adapter.c:357-386` sets `GspSystemInfo.bIsPrimary` (`+0x380`) in GSP init args.
  3. `nvidia_rs_drm.c:3086-3088,3170-3173` **keeps `efifb`/`simpledrm` alive during GSP boot and only calls `aperture_remove_conflicting_pci_devices()` *after* KMS display setup succeeds**. If KMS fails, `efifb` continues displaying panic/console logs.

### 2.2 Does Booting GSP-RM Tear Down or Reset the VBIOS Scanout?

Tracing the pre-boot and GSP-RM boot sequence in `core/nv-core/src/gpu/ga10x_gsp.rs` and `reference/nvdriver/src/nvidia/kernel/{adapter_start.rs,ga10x.rs,ga10x_mem.rs,ga10x_gsp.rs}`:

1. **Cold reset hazard (`adapter_start.rs`)**: `adapter_start.rs` writes `NV_PMC_ENABLE` / resets engines (including `PDISP` bit 30). **We must NOT reset `PDISP` during Stage 1/early GSP bring-up**, or the VBIOS scanout immediately goes black.
2. **Kernel GSP boot (`ga10x_gsp.rs:2967-3005`, `core/nv-core/src/gpu/ga10x_gsp.rs:888-1018`)**:
   - Reads `NV_PDISP_VGA_WORKSPACE_BASE` (`0x625f04`) and `local_memory_range_mb` (`0x100ce0`).
   - Places `vga_workspace` (top ~1 MiB of VRAM), `FRTS` (1 MiB), `WPR2`, `booter`, `ELF`, and `GSP heap` at the **top of VRAM** (`fb_size - ~256 MiB .. fb_size`), leaving the bottom of VRAM (where GOP lives at offset `0`) untouched.
   - Executes `FWSEC-FRTS` on GSP falcon (`tu_fwsec`) and `booter-load` on SEC2 (`tu_booter`). Neither inherently requires resetting PDISP.
3. **`bar1_identity(true)` (`ga10x.rs:1299`, `ga10x_mem.rs:664-792`)**:
   - Replaces GSP-RM's `bar1_pde` root with a 1:1 2 MiB-page identity map covering `[0, min(bar1_size, align_up(fb_length, 512 MiB)))` (`core/nv-core/src/gpu/ga10x_gsp.rs:152-159` — on a 256 MiB non-ReBAR RTX 2060, `[0, 256 MiB)` maps 1:1 to VRAM `[0, 256 MiB)`), then writes/reads a 4-byte probe at `heap_base + 0x1000`.
   - Since EFI GOP is normally at VRAM `0x0`, the 1:1 BAR1 mapping preserves `BAR1 + 0x0 -> VRAM 0x0` for CPU/XNU writes.
4. **Closed GSP-RM firmware `INIT_DONE` `[Unverified / High Risk]`**:
   - Once GSP-RM finishes booting and executes `NV2080`/internal GPU init (`GSP_INIT_DONE`), closed-source `gsp_tu10x.bin` initializes display RM / `NV_PDISP` state and may re-gate display clocks, overwrite SOR/head registers, clear VGA/GOP scanout, or re-zero BAR1/instmem depending on `GspSystemInfo.bIsPrimary` (`ga10x_adapter.c:364`) and `bPreserveVideoMemoryAllocations` / VGA state. **Even in `reference/nvdriver` on Linux (GA102), continuous flicker-free `efifb` scanout *past* `GSP_INIT_DONE` without re-modesetting has not been established `[Unverified]`.**

### 2.3 Feasibility & Concrete Risks of a "Stage 1" Firmware Surface Passthrough

- **Pure XNU-only Stage 1 (pre-GSP-RM)**: **100% feasible and safe.** An `IOFramebuffer` subclass reads `PE_Video` (`getConsoleInfo`), maps `[v_baseAddr, v_baseAddr + v_rowBytes * v_height)` via `IODeviceMemory::withRange(peVideo.v_baseAddr, ...)`, and exposes the active GOP mode as a fixed mode to `WindowServer` without touching `NV_PDISP` or GSP.
- **Stage 1 alongside GSP-RM boot (keep GOP scanning out while booting GSP-RM, then switch)**: **Partially feasible, high risk after `GSP_INIT_DONE`.**
- **Concrete risks**:
  1. **GSP-RM `INIT_DONE` blanking `[Unverified]`**: `gsp_tu10x.bin` may reset or blank the VBIOS DP head/SOR during `GSP_INIT_DONE`, leaving the sole monitor black until Stage 2 modeset runs.
  2. **VGA/GOP VRAM corruption (`bar1_check` / `heap_base`)**: `parse_static_info` picks `heap_base` from the largest unprotected FB region (`core/nv-core/src/gpu/ga10x_gsp.rs:2027-2045`), which starts at VRAM `0x0`! Both `ga10x_mem.rs` `bar1_check` (`heap_base + 0x1000` — right inside a 1920x1080x32 GOP surface of ~8 MiB!) and any `0x0040`/`0x003e` VRAM allocation at `heap_base` will corrupt the live GOP screen unless the GOP range `[0, gop_vram_end)` (e.g. first 16 MiB) is explicitly reserved/excluded from the host VRAM allocator.
  3. **Non-zero GOP VRAM offset vs. `bar1_identity(true)`**: If VBIOS placed the GOP scanout at a non-zero offset inside VRAM (remapped by VBIOS's initial BAR1 page tables to `BAR1 + 0x0`), switching to `bar1_identity(true)` immediately disconnects CPU writes via `v_baseAddr` from what PDISP is scanning out (causing freeze/garbage).
  4. **No hardware VBL / hotplug until RM/PDISP IRQs work**: Stage 1 must run either timer-driven synthetic VBL (`handleVBL`) or lockless PDISP reads (`0x611c00`), and **must not** touch `NV_PDISP` interrupts before verifying the DP head stays alive.
  5. **256 MiB BAR1 ceiling (without ReBAR)**: On macOS Hackintosh with ReBAR off, BAR1 is typically 256 MiB (`PCI BAR1`); Stage 1/2 linear scanout surfaces must stay within `[0, min(bar1_size, ...))` (or `[16 MiB, 256 MiB)` once Stage 2 takes over) so CPU/`WindowServer` can directly map `kIOFBSystemAperture`.

---

## 3. macOS `IOFramebuffer` Requirements for `WindowServer` on macOS 26 (`x86_64`)

### 3.1 Architecture & Recent macOS (`26.x` Tahoe) Changes

- **`IOGraphicsFamily` (`com.apple.iokit.IOGraphicsFamily`, v600, `OSBundleRequired = Safe Boot`) is still present and active on x86_64 macOS 26.7**: verified at `/System/Library/Extensions/IOGraphicsFamily.kext/Info.plist:10-46,115-136`. (Only Apple Silicon uses `IOMobileGraphicsFamily`.)
- **Driver matching**: Graphics drivers match `IOPCIDevice` with `IOMatchCategory = IOFramebuffer` (`AppleIntelCFLGraphicsFramebuffer.kext/Contents/Info.plist:209-220`, `AMDRadeonX6000Framebuffer.kext/Contents/Info.plist:54-70`, `AppleVirtualGraphics.kext/Contents/Info.plist:45-74`). Note: PCI `NVDCore` (parent) and `NVDFramebuffer` (either directly on `IOPCIDevice` with `NVDCore` as child/provider, or `NVDCore` publishing an `NVDDisplay` nub) must avoid conflicting `IOMatchCategory` claims.
- **`IONDRVFramebuffer` is legacy; modern `IOFramebuffer` additions**:
  - `IOFramebuffer.h:989-992` introduces `setBackingFramebuffer(const IOPixelInformation *info, uint32_t bufferCount, void *mappedAddress[])` and `switchBackingFramebuffer(uint32_t bufferIndex)` for multi-buffered kernel-managed backing surfaces (`[Inference]` useful for double/triple-buffered flips or virtualized FBs, though standard `getApertureRange` still exists).
  - `IOFramebuffer.h:155-238` adds `addFramebufferNotificationWithOptions(...)`, `kIOFBNotifyGroupID_*`, `kIOFBNotifyWSAAWillEnterDefer` / `WSAADidExitDefer` (WindowServer / IOAccelerator synchronization), and `kIOFBHDRMetaDataAttribute` / `kIOFBVariableRefreshRate` (`IOGraphicsTypes.h:275-290`).

### 3.2 Minimal `IOFramebuffer` Virtual Methods Required for `WindowServer`

`IOFramebuffer` inherits from `IOGraphicsDevice` (`IOGraphicsDevice.h:32-45`) and `IOService` (`IOFramebuffer.h:284`).

**A. Mandatory C++ Pure Virtuals (`= 0`)** (`IOFramebuffer.h:535-650`):
1. `getApertureRange(IOPixelAperture aperture)` (`:535`) — for `kIOFBSystemAperture` (`0`), return a retained `IODeviceMemory` covering **only** the linear framebuffer VRAM range (must NOT expose MMIO registers!). For Stage 1, wrap `peVideo.v_baseAddr` (`v_rowBytes * v_height`).
2. `getPixelFormats()` (`:586`) — return double-NUL-terminated string, e.g. `"PPPPPPPP\0"` (`IO32BitDirectPixels`, defined in `IOGraphicsTypes.h`, `x8r8g8b8` / `a8r8g8b8`).
3. `getDisplayModeCount()` (`:594`) — number of supported modes (`1` in Stage 1, EDID + scaled modes in Stage 2).
4. `getDisplayModes(IODisplayModeID *allDisplayModes)` (`:603`) — array of non-reserved IDs (`1 .. 0x7fffffff`).
5. `getInformationForDisplayMode(IODisplayModeID displayMode, IODisplayModeInformation *info)` (`:613`) — fill `nominalWidth`, `nominalHeight`, `refreshRate` (16.16 fixed-point, e.g. `240 << 16`), `maxDepthIndex` (`0`), `flags` (`kDisplayModeValidFlag | kDisplayModeSafeFlag | kDisplayModeDefaultFlag`).
6. `getPixelFormatsForDisplayMode(IODisplayModeID displayMode, IOIndex depth)` (`:624`) — documented obsolete; **must return `0`**.
7. `getPixelInformation(IODisplayModeID displayMode, IOIndex depth, IOPixelAperture aperture, IOPixelInformation *pixelInfo)` (`:636`) — fill `bytesPerRow`, `bytesPerPlane` (`0`), `bitsPerPixel` (`32`), `pixelType` (`kIORGBDirectPixels`), `componentCount` (`3`), `bitsPerComponent` (`8`), `componentMasks` (`0x00ff0000, 0x0000ff00, 0x000000ff`), `pixelFormat` (`IO32BitDirectPixels`), `activeWidth`, `activeHeight`.
8. `getCurrentDisplayMode(IODisplayModeID *displayMode, IOIndex *depth)` (`:648`).

**B. Practically Required Overrides for `WindowServer`bring-up** (`IOFramebuffer.h:466-988`):
- **Lifecycle & startup**:
  - `start(IOService *)` / `stop(IOService *)` (`:467-468`), `getWorkLoop()` (`:474`), `isConsoleDevice()` (`:516` — return `true` when matching `PE_Video`), `enableController()` (`:578` — hardware/surface init happens here, **not** in `start()`, per doc comment `:574`), `getStartupDisplayMode(displayMode, depth)` (`:692`), `setDisplayMode(displayMode, depth)` (`:659` — in Stage 1 accept current mode and return `kIOReturnSuccess`, reject mismatched modes or no-op if single-mode; in Stage 2 execute RM Core/Window modeset).
  - `getVRAMRange()` (`:543` — strongly recommended so IOGraphics/WindowServer sees total mappable VRAM aperture; must not include registers).
  - `getTimingInfoForDisplayMode(displayMode, IOTimingInformation *info)` (`:757` — fill `detailedInfo.v2` and set `kIODetailedTimingValid` so macOS recognizes exact refresh/pixel clock, e.g. 1920x1080@240 Hz).
- **Attributes & Connections / EDID** (`IOFramebuffer.h:733-812,923-946`, `IOGraphicsTypes.h:257-290,1061-1096`):
  - `getConnectionCount()` (`:786` — `1` per `IOFramebuffer` head; multihead uses multiple `IOFramebuffer` instances!).
  - `getAttribute(IOSelect attribute, uintptr_t *value)` / `setAttribute(attribute, value)`:
    - `kIOPowerAttribute` (`'powr'`): drive `handleEvent(kIOFBNotifyWillPowerOff / kIOFBNotifyDidPowerOn)` (`:547-559,728`).
    - `kIOHardwareCursorAttribute` (`'crsr'`): return `0` (false) in Stage 1/2 so `IOFramebuffer` draws its built-in **software cursor** (`:739,849`), or `1` in Stage 3 when `setCursorImage`/`setCursorState` use `0xc57a`.
  - `getAttributeForConnection(connectIndex, attribute, uintptr_t *value)` / `setAttributeForConnection(...)`:
    - `kConnectionEnable` (`'enab'`): report/toggle active state (`1` in Stage 1).
    - `kConnectionSupportsHLDDCSense` (`'hddc'`): return `kIOReturnSuccess` (`:805`) so `IODisplay` queries `hasDDCConnect` / `getDDCBlock`.
    - `kConnectionDisplayParameters` (`'parm'`), `kConnectionChanged` (`'chng'`): handle gracefully (`kIOReturnUnsupported` if unused in Stage 1, or supply DP link/params cleanly).
    - `kIOCapturedAttribute` (`:793`): disable hotplug interrupts when captured.
  - `connectFlags(connectIndex, displayMode, IOOptionBits *flags)` (`:883`): mark valid/safe/default modes (default superclass marks all valid|safe if unimplemented `:873`).
  - `hasDDCConnect(connectIndex)` (`:930`) & `getDDCBlock(connectIndex, blockNumber, blockType, options, data, length)` (`:944`):
    - Stage 1: either return `false` (`hasDDCConnect`) so `AppleDisplay` comes up with synthesized/default display info, or feed cached EDID via `0x00730108` once RM is up.
    - Stage 2: return `true` and supply 128-byte EDID blocks from GSP-RM `0x00730108`.
- **Interrupts (VBL & Hotplug)** (`IOFramebuffer.h:565,961-984`):
  - `registerForInterruptType(interruptType, IOFBInterruptProc proc, OSObject *target, void *ref, void **interruptRef)`: handle `kIOFBVBLInterruptType` (`'vbl '`) and `kIOFBConnectInterruptType` (`'dci '`).
  - `unregisterInterrupt(interruptRef)`, `setInterruptState(interruptRef, state)`.
  - Note: `IOFramebuffer` provides `handleVBL(IOFramebuffer *inst, void *)` (`:565`) to trigger registered VBL callbacks and `vblSemaphore` (`:344`).
  - Stage 1 can use an `IOTimerEventSource` firing every ~16.6 ms (or 4.16 ms) calling the registered `kIOFBVBLInterruptType` `IOFBInterruptProc` (`[Inference]` standard technique for software/headless framebuffers); Stage 2/3 switches to hardware MSI/PDISP `LAST_DATA` (`0x611c00`/`0x611800`/`0x611d80`).
- **Gamma / Power / Cursor**:
  - `setGammaTable(...)` (`:425,721`): return `kIOReturnSuccess` (no-op until LUT programming is added).
  - Power management: `IOFramebuffer` expects subclasses to register `IOPMPowerState`s (e.g. 2 or 3 states via `registerPowerDriver` / `setPowerState`) and handle `kIOPowerAttribute` (`IOFramebuffer.h:728`).
  - `setCursorImage` / `setCursorState` / `convertCursorImage` (`:823-845`): optional; leave `kIOHardwareCursorAttribute = 0` initially.

### 3.3 Required IORegistry Properties

From SDK headers (`IOGraphicsTypes.h:1459-1733`, `IOFramebuffer.h:257-258`) and Apple system bundles:
- **On the `IOFramebuffer` nub/provider or instance**:
  - `IOFBMemorySize` (`kIOFBMemorySizeKey`, `IOGraphicsTypes.h:1479`) — `OSNumber` bytes of available VRAM / FB memory (e.g., `256 MiB` or `6 GiB`).
  - `IOFBDependentID` / `IOFBDependentIndex` (`IOFramebuffer.h:257-258`) — needed for multihead ordering (`Stage 3`), optional single-head.
  - `VRAM,totalMB` / `device_type` = `"display"` / `AAPL,slot-name` (informational / expected by some user-space tools).
  - `IODisplayEDID` (`kIODisplayEDIDKey`, `IOGraphicsTypes.h:1583`) — populated automatically by `IODisplay` (`AppleDisplay` from `IOGraphicsFamily.kext/Info.plist:60-70`) when `getDDCBlock` returns EDID, or can be published on the framebuffer/display node.
  - `IODisplayIsDigital` (`kIODisplayIsDigitalKey`, `IOGraphicsTypes.h:1588`) — boolean `true` for DP.
  - `IOFBConfig` / `IOFBModes` (`IOGraphicsTypes.h:1572-1573`) — populated by `IOFramebuffer` base class itself during `setupForCurrentConfig()` (`IOFramebuffer.h:518`).

### 3.4 How `WindowServer` Gets Its Compositing Surface & Whether `IOAccelerator` Is Mandatory on Tahoe 26

1. **System evidence on macOS 26.7**:
   - `/System/Library/Extensions/AppleVirtualGraphics.kext/Contents/Info.plist:1-94` still ships in macOS 26.7 (`LSMinimumSystemVersion = 26.7`, `BuildMachineOSBuild = 23A344017`, `DTPlatformVersion = 26.7.1`) and links **only** `com.apple.iokit.IOGraphicsFamily` and `com.apple.iokit.IOPCIFamily` — **no `IOAcceleratorFamily2`** (`Info.plist:80-90`).
   - `/System/Library/Extensions/IOAccelerator2D.plugin/Contents/Info.plist:12-61` still ships in macOS 26.7 matching `IOProviderClass = IOFramebuffer` (`IOAccelerator2DFactory`).
   - `/System/Library/Extensions/AppleIntelCFLGraphicsFramebuffer.kext/Contents/Info.plist:156` retains `ForceAccelBacked = 0`.
2. **Surface & fallback mechanism**:
   - `IOFramebuffer` base class (`IOFramebuffer.h:279-282,530-535`) maps `getApertureRange(kIOFBSystemAperture)` into `WindowServer` via `IOFramebufferUserClient` (`IOGraphicsLib.h` / `IOConnectMapMemory`). `IOAccelerator2D.plugin` attaches to `IOFramebuffer` to provide software 2D fallback (`IOFramebuffer.h:281`: *"IOFramebuffer provides simple dumb framebuffer operation - acceleration for 2D, 3D and video may be provided by a separate implementation of the IOAccelerator class"*).
   - When an `IOAccelerator` (Metal/IOSurface-backed display pipe) is present, `WindowServer` (`SkyLight`) allocates `IOSurface`s / Metal render targets in `IOAccelerator` and swaps/presents them to the display pipe.
   - **Without an `IOAccelerator` (Stage 1 & Stage 2)**: **Based on Apple still shipping `AppleVirtualGraphics.kext` (no `IOAccelerator`) and `IOAccelerator2D.plugin` (matching `IOFramebuffer`) on macOS 26.7, `WindowServer` still supports software compositing directly into the `IOFramebuffer` linear aperture `[Inference / Unverified on bare-metal macOS 26.7 Tahoe]`.** Expect slow CPU-rendered UI, no Metal transparency/blur acceleration or Metal apps, and possible `SkyLight` quirks if a Metal device is strictly assumed by newer Tahoe WindowServer code paths — which Stage 1/2 testing will confirm directly.

---

## 4. Staged Implementation & Safe Verification Plan

All hardware work must follow `/Volumes/Data/Projects/nvdriver-macos/AGENTS.md`:
- Keep `core/` unmodified for macOS-only logic; implement macOS IOKit/XNU shims in `kernel/kext/` and `kernel/nv-xnu/`.
- Keep `-nvdoff` kill-switch active in both `NVDCore::probe`/`start` (`NVDCore.cpp:12-42`) and any new `IOFramebuffer` subclass `probe`/`start` so booting with `-nvdoff` cleanly aborts driver attach and falls back to macOS EFI VESA/GOP graphics!

### Stage 0 (Prerequisite Gate): Headless Bring-Up & Safe Recovery Setup
- **Deliverables**:
  - Recovery checklist verified before any `IOFramebuffer` touches hardware: boot loader (OpenCore) entry with `-nvdoff` tested (`NVDCore` logs skip message and exits cleanly), SSH / serial / remote screen sharing enabled on the host if available, clean `NVD_BUILD=$HOME/nvd-build` build on APFS.
  - Headless `IOFramebuffer` smoke test (optional virtual dummy mode or `IORegistry` attach check while still keeping `NVDFramebuffer` probe disabled via `-nvdfboff` boot-arg or low `IOProbeScore` until ready).

### Stage 1: EFI GOP Firmware Surface Passthrough (`WindowServer` on Dumb Linear FB)
- **Goal**: Get macOS `WindowServer` rendering the desktop onto the existing EFI GOP framebuffer with **zero GPU display register writes** first, then verify coexistence with `NVDCore` BAR0/BAR1 mapping.
- **Dependencies on Kernel Core**:
  - None for Phase 1A (pure `IOFramebuffer` over `PE_Video`).
  - Phase 1B adds BAR0 MMIO read-only mapping (`NV_PMC_BOOT_42`, `NV_FUSE_STATUS_OPT_DISPLAY = 0x21c04`) and `PE_Video` verification against PCI BAR1 (`v_baseAddr` within BAR1 `[bar1_base, bar1_base + bar1_size)`).
- **Concrete Deliverables**:
  1. `NVDFramebuffer` subclass of `IOFramebuffer` (`kernel/kext/NVDCore/` or sibling plugin in same kext) honoring `-nvdoff` and `-nvdfboff` boot-args.
  2. Read `PE_Video` via `getPlatform()->getConsoleInfo(&peVideo)` (`IOPlatformExpert.h:262`), verify `v_baseAddr` lies in BAR1 (`IOPCIDevice::getDeviceMemoryWithRegister(kIOPCIConfigBaseAddress1)`).
  3. Implement minimal `IOFramebuffer` virtuals (`Section 3.2`): single mode from `peVideo.v_width x v_height` (`32bpp`), `getApertureRange(kIOFBSystemAperture)` returning `IODeviceMemory::withRange(peVideo.v_baseAddr, peVideo.v_rowBytes * peVideo.v_height)`, `isConsoleDevice() == true`, `kIOPowerAttribute` + `handleEvent`, `hasDDCConnect() == false`, and `IOTimerEventSource` (~60 Hz) driving `kIOFBVBLInterruptType` callbacks (`handleVBL`).
  4. Reserve `[0, max(16 MiB, align_up(v_rowBytes * v_height, 2 MiB)))` in `nv-xnu` VRAM allocator design so Stage 1B/2 never allocates over the active GOP scanout.
- **Safe Single-GPU Test Steps**:
  1. Offline build & symbol check (`kmutil libraries`, `nm`, `otool`) — no `kextload`.
  2. Coordinator-only controlled test: verify `-nvdoff` boot recovery first; then boot with `NVDFramebuffer` enabled, inspect `ioreg -l -w0 | grep -E "IOFramebuffer|AppleDisplay|WindowServer"` and `log show` over SSH/console. Verify whether `WindowServer` starts and draws login window / desktop in software mode via `PE_Video` (resolves `[Unverified]` question from 3.4 safely without touching PDISP or GSP).

### Stage 2: GSP-RM Boot + Real Native Modeset (`1920x1080@240 Hz` DP, 1 Head)
- **Goal**: Boot GSP-RM (`gsp_tu10x.bin`), discover the DisplayPort monitor + EDID via `0x0073` RM controls, train DP link, allocate a contiguous VRAM scanout surface outside `[0, 16 MiB)` (or re-use/swap clean buffer), and perform a real `0xc57d` Core + `0xc57e` Window modeset on head `0`.
- **Dependencies on Kernel Core**:
  - **PCI / IRQ / DMA**: `IOPCIDevice` BAR0 (`16 MiB` MMIO), BAR1 (`256 MiB`+ aperture), MSI interrupt vector wired to `nv-xnu` event dispatcher (`ga10x_events.rs` equivalent), physically contiguous sysmem DMA allocator (`IOBufferMemoryDescriptor::inTaskWithPhysicalMask(..., kIOMemoryPhysicallyContiguous)`).
  - **GSP Boot (`core/nv-core/src/gpu/ga10x_gsp.rs`)**: VBIOS ROM read via PROM (`0x300000`), `FWSEC-FRTS` on GSP falcon, `tu_booter` on SEC2, `gsp_tu10x.bin` LibOS2 boot + command/message queues (`R580` ABI). **Skip `NV_PMC_ENABLE` bit-30 `PDISP` reset until modeset is ready.**
  - **BAR1 Identity & VRAM Allocator**: 1:1 `bar1_identity` page tables (`ga10x_mem.rs`) preserving `[0, 16 MiB)` until Stage 2 flips head `0` to the new scanout buffer; `disp_instmem_pa` (64 KiB VRAM) + `0x2080_0a49` + `0x2080_0a58` + host-side `0x0002` ContextDMA (`gsp_route.rs:5611-5920`).
  - **RM Client API**: `ALLOC_ROOT` (`0x0000`), `ALLOC_DEVICE` (`0x0080`), `ALLOC_SUBDEVICE` (`0x2080`), `0x0073`, `0xc570`, `0xc371`, `0xc57d`, `0xc57e`.
- **Concrete Deliverables**:
  1. Port `gsp_boot` / `ga10x_gsp` / `gsp_route` / `0x0002` ContextDMA & `nvidia_rs_modeset.c` Turing (`0xc570`/`0xc57d`/`0xc57e`) path into `nv-xnu` + `core/nv-core` (fixing/verifying the `0x611d80` vs `0x611a00` register mismatch in `core/nv-core/src/gpu/display_kms.rs:17` vs `reference/nvdriver/src/nvidia/kernel/ga10x_events.rs:208`).
  2. Implement `hasDDCConnect() == true` and `getDDCBlock()` using `0x00730108` EDID bytes; synthesize macOS mode table (`IODisplayModeInformation` + `IODetailedTimingInformationV2`, prioritizing native `1920x1080@240 Hz` plus scaled/boot GOP fallback mode).
  3. Implement `setDisplayMode()` to allocate contiguous VRAM framebuffer (`<= 256 MiB` BAR1-accessible), wrap `getApertureRange(kIOFBSystemAperture)` around that VRAM range, and run the Section 1.4 modeset + flip sequence (`0x00730250` DP link training -> `PRE_MODESET` -> `0xc57d` Core -> `POST_MODESET` -> `0xc57e` Window flip).
  4. Replace Stage 1 timer VBL with hardware `NV_PDISP_FE` `LAST_DATA` VBL interrupt (`0x611c00` / `0x611800` / `0x611d80`) calling `IOFramebuffer::handleVBL()`.
- **Safe Single-GPU Test Steps**:
  1. **Unit & mock tests in `core/`**: Verify `0xc57d` / `0xc57e` Turing pushbuffer generation, EDID parsing for `1920x1080@240 Hz` (pixel clock ~550–600 MHz, >340 MHz HDMI/DP boundary), and `0x611d80`/`0x611800` IRQ bit math.
  2. **Headless RM display dry-run (keeps Stage 1 GOP live if possible)**: Boot GSP-RM with Stage 1 `NVDFramebuffer` active, test `0x00730102` / `0x00730107` / `0x00730108` over SSH/logs to confirm EDID reads from the physical 240 Hz DP monitor without tearing down head `0`, and check whether `GSP_INIT_DONE` blanks GOP.
  3. **Live modeset test**: Trigger `setDisplayMode()` on `enableController()` with automatic watchdog timer or SSH control; verify `1920x1080@240 Hz` signal lock on monitor OSD, `WindowServer` desktop + cursor responsiveness, and hardware VBL IRQ count advancing smoothly in `ioreg`. Boot with `-nvdoff` if black-screen recovery is needed.

### Stage 3: Multi-Head, Hotplug, HW Cursor, Zero-Copy Flips, HDR / VRR
- **Goal**: Full desktop display fidelity and readiness for Metal / `IOAccelerator` integration (`docs/PLAN.md`).
- **Concrete Deliverables**:
  1. **Multi-head (`NVDFramebuffer` per head `0..3`)**: Spawn up to 4 `IOFramebuffer` instances with `IOFBDependentID` / `IOFBDependentIndex` (`IOFramebuffer.h:257-258`) sharing one `0xc570` / `0xc57d` Core channel and allocating per-head `0xc57e` Window + `0xc57a` Cursor channels.
  2. **Hotplug (`kIOFBConnectInterruptType`)**: Subscribe to GSP-RM `EVENT_POST_EVENT` (`0x1003`, `ga10x_gsp.rs:2272`) hotplug events, update `hasDDCConnect` / mode list, and invoke `kIOFBConnectInterruptType` callback so `WindowServer` re-probes dynamically.
  3. **Hardware Cursor (`0xc57a` PIO)**: Return `1` for `kIOHardwareCursorAttribute`, implement `setCursorImage()` (via `convertCursorImage()` to `A8R8G8B8` in VRAM + `CURS_SET_SURFACE` / `0xc57a`) and `setCursorState()` (PIO writes to `0x6d8000 + h*0x1000 + 0x208/0x200`).
  4. **Vblank-synchronized flips & `IOAccelerator` display pipe bridge**: Wire `0xc57b` (`NVC57B_WINDOW_IMM_CHANNEL_DMA`) / `0xc57e` flips and `setBackingFramebuffer`/`switchBackingFramebuffer` (`IOFramebuffer.h:989-992`) or `IOAccelerator` display-pipe notifications (`kIOFBNotifyGroupID_AppleIOAccelDisplayPipe` `:220`) once `IOSurface`/Metal engine brings up rendering.
  5. **HDR & VRR (later)**: Expose `kIOFBVariableRefreshRate` (`'vrr?'`) and `kIOFBHDRMetaDataAttribute` (`'hdrm'`) (`IOGraphicsTypes.h:279,290`), mapping VRR raster extension (`MIN_FRAME_INTERVAL`) and 10-bit pixel formats (`IO30BitDirectPixels` / `R10G10B10A2`) on `0xc57d`/`0xc57e`.
- **Safe Single-GPU Test Steps**:
  1. Test HW cursor toggle via `kIOHardwareCursorAttribute` gated behind a boot-arg (`-nvdhwcursor`).
  2. Test DP cable unplug/replug over SSH + `ioreg` display state verification (`IOFBConnectInterruptType` delivery + DP re-training).
  3. Run automated VBL vsync jitter & multi-monitor tests (secondary HDMI/DP output) before enabling VRR/HDR flags by default.
