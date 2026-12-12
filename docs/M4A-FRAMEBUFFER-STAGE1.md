# Milestone M4a: `NVDFramebuffer.kext` Stage 1 (EFI GOP Passthrough)

Milestone M4a implements the standalone, clean-room Stage 1 `IOFramebuffer` kernel
extension (`kernel/kext/NVDFramebuffer/`, `org.nvdriver.NVDFramebuffer`) per
[docs/DISPLAY-PLAN.md](DISPLAY-PLAN.md). Its sole job in Stage 1 is to expose
the active UEFI GOP boot framebuffer (`PE_Video`) to macOS `WindowServer` as a
dumb linear framebuffer with **zero GPU display register writes** and zero
dependency on GSP-RM, establishing a safe baseline before Stage 2 native
modesetting.

> **Runtime status**: Per [AGENTS.md](../AGENTS.md) hardware-safety rules (the
> RTX 2060 TU106 is the sole display adapter on this host), `NVDFramebuffer.kext`
> has been built and statically verified only (`kmutil libraries`, `plutil`,
> `nm`, `otool`); it has **not** been loaded or tested on live hardware.

---

## 1. Architecture & Implementation

### 1.1 Files Created

- `kernel/kext/NVDFramebuffer/NVDFramebuffer.hpp` / `NVDFramebuffer.cpp`:
  `class NVDFramebuffer : public IOFramebuffer`
- `kernel/kext/NVDFramebuffer/NVDFramebuffer_info.c`:
  `KMOD_EXPLICIT_DECL(org.nvdriver.NVDFramebuffer, "0.1.0", _start, _stop)`
- `kernel/kext/NVDFramebuffer/Info.plist`:
  Bundle metadata, IOKit personality (`NVDFramebufferTU106`), and `OSBundleLibraries`
- `tools/build-fb-kext.sh`:
  Out-of-tree APFS build (`$NVD_BUILD/NVDFramebuffer.kext`) and `--verify`
  static verification script

### 1.2 IOKit Matching & Coexistence with `NVDCore`

In Stage 1, `NVDFramebuffer` matches directly on `IOPCIDevice` (`IOPCIPrimaryMatch
= 0x1f0810de`, `IOProbeScore = 100`) with `IOMatchCategory = IOFramebuffer`,
mirroring Apple's `AppleVirtualGraphics` and `AppleIntelCFLGraphicsFramebuffer`
pattern:

- `NVDCore` matches `IOPCIDevice` under its default match category and owns PCI
  device `open()` / BAR0 / MSI / GSP-RM bring-up.
- `NVDFramebuffer` matches under `IOMatchCategory = IOFramebuffer`, **never**
  calls `IOPCIDevice::open(this)`, and performs only a read-only lookup of
  `kIOPCIConfigBaseAddress1` (`getDeviceMemoryWithRegister`) to validate that
  the EFI GOP physical address lies within PCI BAR1.
- In Stage 2, once `NVDCore` publishes an `NVDDisplayNub` per active display
  head, `NVDFramebuffer` can switch (or add a personality) to match
  `IOProviderClass = NVDDisplayNub` instead of `IOPCIDevice`.

### 1.3 Boot-Arg Safety Gates

Both `NVDFramebuffer::probe()` and `NVDFramebuffer::start()` (and
`enableController()`) check `PE_parse_boot_argn` for:

- `-nvdoff` (global driver kill-switch shared with `NVDCore`)
- `-nvdfboff` (framebuffer-specific kill-switch)

If either boot-arg is present, `NVDFramebuffer` logs and aborts attach cleanly,
falling back to macOS EFI GOP console output.

### 1.4 EFI GOP Handoff & Validation (`PE_Video`)

During `start()`, before invoking `IOFramebuffer::start(provider)`:

1. Calls `getPlatform()->getConsoleInfo(&fBootVideo)` (`IOPlatformExpert.h`) to
   retrieve `v_baseAddr`, `v_width`, `v_height`, `v_rowBytes`, and `v_depth`.
2. Rejects invalid/headless console states (`v_baseAddr == 0`, `v_width == 0`,
   `v_height == 0`, `v_rowBytes == 0`, unsupported depth `!= 32`, or
   overflowing/undersized `v_rowBytes < v_width * 4`).
3. Computes `fbSize = v_rowBytes * v_height` and checks (read-only, non-fatal
   warning if mismatched) whether `[v_baseAddr, v_baseAddr + fbSize)` falls
   within PCI BAR1 (`kIOPCIConfigBaseAddress1`).
4. Publishes registry properties:
   - `IOFBMemorySize`: BAR1 length (or `fbSize` if no PCI BAR1)
   - `AAPL,boot-display`: `true`
   - `NVDStage`: `1`

### 1.5 Implemented `IOFramebuffer` Contract

- **Apertures & VRAM**:
  - `getApertureRange(kIOFBSystemAperture)` returns a retained
    `IODeviceMemory::withRange(v_baseAddr, fbSize)` covering only the linear GOP
    framebuffer (never MMIO registers).
  - `getVRAMRange()` returns retained PCI BAR1 `IODeviceMemory` (or the GOP
    aperture if BAR1 is absent).
  - `isConsoleDevice()` returns `true` when GOP state is valid.
- **Mode & Pixel Format**:
  - `getPixelFormats()` returns `IO32BitDirectPixels "\0"` (`"--------RRRRRRRRGGGGGGGGBBBBBBBB\0"`).
  - `getDisplayModeCount()` returns `1`; `getDisplayModes()` returns mode ID `1`.
  - `getInformationForDisplayMode()` reports `v_width x v_height`, `60 << 16`
    (16.16 fixed-point 60 Hz), `maxDepthIndex = 0`, and
    `kDisplayModeValidFlag | kDisplayModeSafeFlag | kDisplayModeDefaultFlag`.
  - `getPixelFormatsForDisplayMode()` returns `0` (per `IOFramebuffer.h`).
  - `getPixelInformation()` fills `IOPixelInformation` for 32 bpp `X8R8G8B8`
    (`kIORGBDirectPixels`, 3 components, 8 bpc, masks `0x00ff0000 / 0x0000ff00 / 0x000000ff`,
    `v_rowBytes`).
  - `getTimingInfoForDisplayMode()` populates `IOTimingInformation` (`kIOTimingIDInvalid`,
    `kIODetailedTimingValid`, `detailedInfo.v2` at 60 Hz).
  - `getCurrentDisplayMode()` / `getStartupDisplayMode()` return mode `1`, depth `0`.
  - `setDisplayMode()` accepts `(1, 0)` as a no-op and returns
    `kIOReturnUnsupported` for other modes.
- **Attributes, Connections, DDC, & Gamma**:
  - `getConnectionCount()` returns `1`.
  - `getAttribute()` / `setAttribute()` handle `kIOPowerAttribute` (invoking
    `handleEvent(kIOFBNotifyWillPowerOff)` / `handleEvent(kIOFBNotifyDidPowerOn)`),
    `kIOHardwareCursorAttribute = 0` (enabling `IOFramebuffer` software cursor),
    `kIOFBDisplayState = kIOFBDisplayState_AlreadyActive`, and
    `kIOFBVariableRefreshRate = 0`.
  - `getAttributeForConnection()` / `setAttributeForConnection()` handle
    `kConnectionEnable`, `kConnectionCheckEnable`, `kConnectionFlags` (`0`),
    `kConnectionSupportsAppleSense` (`kIOReturnUnsupported`),
    `kConnectionSupportsHLDDCSense` (`kIOReturnSuccess`), `kIOCapturedAttribute`,
    and `kConnectionPower`.
  - `connectFlags()` sets `kDisplayModeValidFlag | kDisplayModeSafeFlag | kDisplayModeDefaultFlag`.
  - `hasDDCConnect()` returns `false` and `getDDCBlock()` returns `kIOReturnUnsupported`
    (no EDID fetch in Stage 1).
  - Both `setGammaTable()` overloads return `kIOReturnSuccess` as no-ops.
- **Synthetic 60 Hz VBL Timer**:
  - `registerForInterruptType()` supports `kIOFBVBLInterruptType` (`'vbl '`)
    and `kIOFBConnectInterruptType` (`'dci '`).
  - `enableController()` / `start()` attaches an `IOTimerEventSource` to the
    framebuffer's `IOWorkLoop` (`getWorkLoop()`), paced via `clock_get_uptime` +
    `nanoseconds_to_absolutetime(16666667)` + `wakeAtTime()` for drift-free
    ~60 Hz ticks calling the registered `IOFramebuffer::handleVBL` callback.
  - `unregisterInterrupt()`, `setInterruptState()`, `stop()`, and `free()`
    safely disable, `cancelTimeout()`, and detach the timer before calling
    `super::stop(provider)` without holding `fLock` across `cancelTimeout()`.

---

## 2. Build & Static Verification

Command:

```sh
bash tools/build-fb-kext.sh --verify
```

Observed results (exit `0`, `-Wall -Wextra -Werror` with zero warnings):

- Output binary: `$HOME/nvd-build/NVDFramebuffer.kext/Contents/MacOS/NVDFramebuffer`
  (`Mach-O 64-bit kext bundle x86_64`, `40K`).
- `plutil -lint "$HOME/nvd-build/NVDFramebuffer.kext/Contents/Info.plist"`: `OK`.
- `kmutil libraries -p "$HOME/nvd-build/NVDFramebuffer.kext" --all-symbols` vs
  `nm -u`: **363 / 363 undefined symbols resolved** (0 unresolved).
- `kmutil libraries -p "$HOME/nvd-build/NVDFramebuffer.kext" --xml` matches
  `Info.plist` `OSBundleLibraries` exactly:
  - `com.apple.iokit.IOGraphicsFamily`: `600`
  - `com.apple.iokit.IOPCIFamily`: `2.9`
  - `com.apple.kpi.iokit`: `25.6.0`
  - `com.apple.kpi.libkern`: `25.6.0`
  - `com.apple.kpi.mach`: `25.6.0`
- `otool -tV` static codegen check: `xmm/ymm/zmm=0 mmx=0 redzone_neg_rsp=0`.
- Expected symbols verified via `nm`: `_kmod_info` and
  `__ZN14NVDFramebuffer10gMetaClassE`.

---

## 3. Stage 2 Integration Path (`0x0073` / `0xc57d` / `0xc57e` + HW VBL)

Stage 2 replaces the Stage 1 dumb GOP passthrough with GSP-RM display control
and NVDisplay (`TU106`) modesetting while preserving the `IOFramebuffer`
surface contract:

1. **Provider / Nub Split (`NVDDisplayNub`)**:
   - `NVDCore` boots GSP-RM (`gsp_tu10x.bin`), reserves the Stage 1 GOP region
     `[0, max(16 MiB, align_up(fbSize, 2 MiB)))` in the host VRAM allocator,
     allocates `disp_instmem_pa` (64 KiB VRAM, registered via `0x2080_0a49`),
     and allocates RM display objects `0x0073` (`NV04_DISPLAY_COMMON`),
     `0xc570` (`NVC570_DISPLAY`), `0xc371` (`NVC371_DISP_SF_USER`), `0xc57d`
     (`NVC57D_CORE_CHANNEL_DMA`), and per-head `0xc57e` (`NVC57E_WINDOW_CHANNEL_DMA`).
   - `NVDCore` publishes an `NVDDisplayNub` service per active head with an
     interface to invoke RM display controls and pushbuffer submissions;
     `NVDFramebuffer` switches its `Info.plist` `IOProviderClass` from
     `IOPCIDevice` to `NVDDisplayNub` (one `NVDFramebuffer` instance per head).
2. **EDID & Mode Enumeration (`0x0073`)**:
   - `hasDDCConnect(0)` queries `0x00730107` (`GET_CONNECT_STATE`) and returns
     `true` when DisplayPort is connected.
   - `getDDCBlock()` returns 128-byte EDID blocks fetched via `0x00730108`
     (`GET_EDID_BUFFER`).
   - `getDisplayModeCount()` / `getDisplayModes()` / `getInformationForDisplayMode()` /
     `getTimingInfoForDisplayMode()` expose the EDID preferred timing (e.g.
     `1920x1080@240 Hz`) plus scaled/fallback modes, alongside `NVDStage = 2`.
3. **Modeset & Scanout Flip (`0xc57d` + `0xc57e`)**:
   - `setDisplayMode(mode, depth)` allocates a contiguous BAR1-accessible VRAM
     scanout surface outside the reserved GOP region, binds its `0x0002`
     `ContextDma` in `disp_instmem_pa`, updates the range returned by
     `getApertureRange(kIOFBSystemAperture)`, and executes:
     - `0x00730250` (`DP_CONTROL`) link training
     - `PRE_MODESET` (`0x00731343` / `0x00731140`) + `0x50700457` (`SET_SOR_FLUSH_MODE`)
     - `0xc57d` Core channel raster/pixel-clock/SOR/window-ownership pushbuffer + `UPDATE`
     - `POST_MODESET` (`0x00731369` / `0x00731152`)
     - `0xc57e` Window channel linear storage (`0x10`), format, geometry, `ContextDma` ISO, and `WIN_UPDATE` flip.
4. **Hardware VBL & Hotplug Interrupts**:
   - Replace the Stage 1 `IOTimerEventSource` with `NV_PDISP_FE` head-timing
     `LAST_DATA` VBL interrupts (`0x611c00` / `0x611800` / `0x611d80` per
     [docs/DISPLAY-PLAN.md](DISPLAY-PLAN.md#L50-L55), pending TU106 hardware
     register verification vs `0x611a00`) routed from `NVDCore`'s MSI handler
     to the registered `kIOFBVBLInterruptType` callback (`IOFramebuffer::handleVBL`).
   - Route GSP-RM `NV_VGPU_MSG_EVENT_POST_EVENT` (`0x1003`) display hotplug
     events to `kIOFBConnectInterruptType` (`fConnectSlot`).
