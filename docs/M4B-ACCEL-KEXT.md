# Milestone M4b: `NVDAccel.kext` (Public `IOAccelerator` Kext)

Milestone M4b implements the clean-room, standalone Stage 1 `IOAccelerator`
kernel extension (`kernel/kext/NVDAccel/`, `org.nvdriver.NVDAccel`) following
**Option A** in [docs/METAL-PLUGIN-ABI.md](METAL-PLUGIN-ABI.md#L254-L273):
subclassing the public `<IOKit/graphics/IOAccelerator.h>` base class from
`IOGraphicsFamily.kext` with **zero dependency on private
`IOAcceleratorFamily2.kext`**. This publishes the IORegistry service and
metadata required for `Metal.framework` to discover and load `NVDMetal.bundle`
(`NVDMTLDevice`), while remaining immune to private `IOAcceleratorFamily2` C++
vtable and struct-size churn across macOS updates.

> **Runtime status**: Per [AGENTS.md](../AGENTS.md) hardware-safety rules (the
> RTX 2060 TU106 is the sole display adapter on this host), `NVDAccel.kext` has
> been built and statically verified only (`plutil`, `kmutil libraries`, `nm`,
> `otool`); it has **not** been loaded or tested on live hardware.

---

## 1. Architecture & Implementation

### 1.1 Files Created

- `kernel/kext/NVDAccel/NVDAccel.hpp` / `kernel/kext/NVDAccel/NVDAccel.cpp`:
  `class NVDAccel : public IOAccelerator` and
  `class NVDAccelUserClient : public IOUserClient`
- `kernel/kext/NVDAccel/NVDAccel_info.c`:
  `KMOD_EXPLICIT_DECL(org.nvdriver.NVDAccel, "0.1.0", _start, _stop)`
- `kernel/kext/NVDAccel/Info.plist`:
  Bundle metadata, IOKit personality (`NVDAccelTU106`), and public
  `OSBundleLibraries`
- `tools/build-accel-kext.sh`:
  Out-of-tree APFS build (`$NVD_BUILD/NVDAccel.kext`) and `--verify` static
  verification script

### 1.2 IOKit Matching, Safety Gates, and Coexistence

- **Match category**: `NVDAccelTU106` matches `IOPCIDevice` (`IOPCIPrimaryMatch
  = 0x1f0810de`, `IOProbeScore = 100`) under `IOMatchCategory = IOAccelerator`.
  This lets `NVDCore` (default match category, owns `IOPCIDevice::open()` /
  BAR0 / MSI / GSP-RM), `NVDFramebuffer` (`IOMatchCategory = IOFramebuffer`),
  and `NVDAccel` (`IOMatchCategory = IOAccelerator`) attach concurrently to the
  same `IOPCIDevice`.
- **Boot-arg safety gates**: Both `NVDAccel::probe()` and `NVDAccel::start()`
  check `PE_parse_boot_argn` for `-nvdoff` (shared global kill-switch) and
  `-nvdacceloff` (accelerator-specific kill-switch), aborting immediately if
  either is present.
- **Read-only PCI identification**: `probe()` and `start()` verify vendor
  `0x10de` and device `0x1f08` via read-only `IOPCIDevice::configRead16`
  (`kIOPCIConfigVendorID` / `kIOPCIConfigDeviceID`) and inspect BAR1 length via
  `getDeviceMemoryWithRegister(kIOPCIConfigBaseAddress1)`. `NVDAccel` **never**
  calls `IOPCIDevice::open(this)` or touches BAR0 MMIO.
- **Accelerator ID**: `start()` allocates a system-wide `IOAccelID` via
  `IOAccelerator::createAccelID(0, &fAccelID)` and releases it via
  `IOAccelerator::releaseAccelID(0, fAccelID)` in `stop()`/`free()`.

### 1.3 Published IORegistry Properties

`NVDAccel::start()` publishes the following properties on the `IOAccelerator`
service before calling `registerService()`:

| Property | Type | Value (Stage 1) | Role |
|---|---|---|---|
| `MetalPluginName` | `OSString` | `"NVDMetal"` | Resolved by `Metal.framework` (`_gpu_bundle_find_trusted`) to `/Library/GPUBundles/NVDMetal.bundle` |
| `MetalPluginClassName` | `OSString` | `"NVDMTLDevice"` | ObjC principal class (`_MTLDevice` subclass) instantiated via `initWithAcceleratorPort:` |
| `MetalStatisticsName` | `OSString` | `"MetalStatistics"` | Metal counter/statistics metadata identifier |
| `IOGLBundleName` | `OSString` | `"AppleMetalOpenGLRenderer"` | Enables Apple's GL 4.1-over-Metal renderer once Metal is functional |
| `model` | `OSString` | `"NVIDIA GeForce RTX 2060"` | Device name for diagnostics / `IOAccelDevice` |
| `VRAM,totalMB` | `OSNumber` (32-bit) | `6144` (or `bar1MB` if ReBAR > 6 GiB) | Total VRAM in MiB (Stage 1 TU106 default; Stage 2 queries `NVDCore`) |
| `PerformanceStatistics` | `OSDictionary` | `vramFreeBytes`, `vramUsedBytes`, `allocCount`, `Device Utilization %`, `hardwareWaitTime` | Telemetry counters for Activity Monitor / diagnostics |
| `NVDStage` | `OSNumber` (32-bit) | `1` | Stage 1 marker |

---

## 2. `NVDAccelUserClient` & External Method Selectors

All client types and selectors are taken from
[docs/METAL-PLUGIN-ABI.md](METAL-PLUGIN-ABI.md#L142-L194),
[docs/metal-abi-dumps/kernel-userclient-selectors.txt](metal-abi-dumps/kernel-userclient-selectors.txt#L21-L31),
`IOAcceleratorFamily2` (`SystemKernelExtensions.kc`), and
`IOAccelerator.framework` (`dyld_shared_cache_x86_64h`).

### 2.1 `IOServiceOpen(..., type, &connect)` Dispatch (`NVDAccel::newUserClient`)

| `type` | Expected Class | Stage 1 Behavior |
|---|---|---|
| `5` | `IOAccelDevice2` (`NVDAccelUserClient`) | Opens `NVDAccelUserClient` (bound to `owningTask`) and returns `kIOReturnSuccess` |
| `0` | `IOAccelSurface` (`kIOAccelSurfaceClientType`) | Logged **once** (deferred to Stage 2) and returns `kIOReturnUnsupported` |
| `0x20` | `IOAccelSurfaceMTL` (`kIOAccelSurface2ClientType`) | Logged **once** (deferred to Stage 2) and returns `kIOReturnUnsupported` |
| Any other (`1..4, 6..9, 0x21`) | Other `IOAcceleratorFamily2` clients | Logged once per category and returns `kIOReturnUnsupported` |

### 2.2 `type = 5` (`IOAccelDevice2::sDeviceMethods`) Selectors (`NVDAccelUserClient`)

| Selector | Name | Shape (In / Out) | Stage 1 Behavior |
|---|---|---|---|
| `0` | `get_config` | `0sc, 0B` / `0sc, 64B` (`NVDAccelDeviceConfigData`) | Populates `vendor_flags = 0x10de`, `device_type = 0x1f08`, `total_texture_memory`, `total_vram_bytes`, `num_engines = 1`, `max_shared_memory_size = 4 GiB`, `max_resource_size = max(3/4 VRAM, 1 GiB)`, `peer_* = 0` |
| `1` | `get_name` | `0sc, 0B` / `0sc, 64B` (`char[64]`) | Copies `"NVIDIA GeForce RTX 2060"` (NUL-terminated) |
| `2` | `get_event_machine` | `0sc, 0B` / `0sc, 600B` | Returns `kIOReturnUnsupported` (deferred to Stage 2 event stamp memory) |
| `3` | `get_surface_info` | `1sc, 0B` / `0sc, 24B` | Returns `kIOReturnUnsupported` (deferred to Stage 2 surface bring-up) |
| `4` | `set_stereo` | `2sc, 0B` / `0sc, 0B` | Returns `kIOReturnUnsupported` (matches `IOAccelDevice2::set_stereo`) |
| `5` | `get_next_global_object_id` | `0sc, 0B` / `0sc, 8B` (`uint64_t`) | Returns monotonically increasing 64-bit object/trace ID |
| `6` | `get_current_trace_filter` | `0sc, 0B` / `0sc, 8B` (`uint64_t`) | Writes `0` and returns `kIOReturnSuccess` |
| `7` | `get_device_info` | `0sc, 0B` / `0sc, 24B` (`NVDAccelDeviceInfoReturnData`) | Writes client's `global_trace_object_id` (`comm_page_address = 0`, `comm_page_size = 0`) and returns `kIOReturnSuccess` |
| `8` | `get_next_gid_group` | `0sc, 0B` / `0sc, 16B` (`NVDAccelDeviceGIDGroupData`) | Allocates contiguous `0x1000000`-ID range `[start, end)` |
| `9` | `set_api_property` | `0sc, 16B` / `0sc, 0B` | Stores up to 16-byte API tag (e.g. `"Metal"`) on the user client |

All external methods enforce `current_task() == fOwningTask`, reject calls when
closed or `NVDAccel::fStopping` is set, and support both inline buffers and
out-of-line `IOMemoryDescriptor` arguments.

---

## 3. Build & Static Verification

Command:

```sh
bash tools/build-accel-kext.sh --verify
```

Observed results (exit `0`, `-Wall -Wextra -Werror` with zero warnings):

- Output binary: `$HOME/nvd-build/NVDAccel.kext/Contents/MacOS/NVDAccel`
  (`Mach-O 64-bit kext bundle x86_64`, `50K`).
- `plutil -lint "$HOME/nvd-build/NVDAccel.kext/Contents/Info.plist"`: `OK`.
- `kmutil libraries -p "$HOME/nvd-build/NVDAccel.kext" --all-symbols` vs
  `nm -u`: **343 / 343 undefined symbols resolved** (0 unresolved).
- `kmutil libraries -p "$HOME/nvd-build/NVDAccel.kext" --xml` matches
  `Info.plist` `OSBundleLibraries` exactly (**public KPIs only**, no
  `IOAcceleratorFamily2` dependency):
  - `com.apple.iokit.IOGraphicsFamily`: `600`
  - `com.apple.iokit.IOPCIFamily`: `2.9`
  - `com.apple.kpi.iokit`: `25.6.0`
  - `com.apple.kpi.libkern`: `25.6.0`
  - `com.apple.kpi.mach`: `25.6.0`
- `otool -tV` static codegen check: `xmm/ymm/zmm=0 mmx=0 redzone_neg_rsp=0`.
- Expected symbols verified via `nm`: `_kmod_info`,
  `__ZN8NVDAccel10gMetaClassE`, and `__ZN18NVDAccelUserClient10gMetaClassE`.

---

## 4. Stage 2 Plan (`IOAccelSurface` / `IOSurface` Compositing & `NVDCore` Wiring)

1. **`NVDCore` Integration & Live Telemetry (`NVDStage = 2`)**:
   - Query physical VRAM size, GPU utilization, and active `vramFreeBytes` /
     `vramUsedBytes` from `NVDCore` instead of using the Stage 1 6144 MiB
     TU106 default, and update `PerformanceStatistics` dynamically.
   - Implement `get_event_machine` (selector `[2]`) backed by a shared
     stamp-memory page if needed by `IOAccelerator.framework` callers.
2. **Surface User Clients (`type = 0` `IOAccelSurface`, `type = 0x20` `IOAccelSurfaceMTL`)**:
   - Implement `NVDAccelSurfaceUserClient : public IOUserClient` handling the
     public `<IOKit/graphics/IOAccelSurfaceConnect.h>` selector table (`[0..17]`:
     `surface_read_lock_options`, `surface_write_lock_options`,
     `set_shape`, `set_shape_backing` / `set_shape_backing_and_length`,
     `set_id_mode`, `set_scale`, `surface_flush`, `surface_control`, `get_state`)
     and `get_surface_info` (selector `[3]` on `type = 5`).
   - Connect `IOSurface` backing IDs (`IOAccelSurfaceSetShapeBacking` /
     `CAMetalLayer` / `SkyLight` drawables) to `NVDCore`'s GPU memory map and
     `NVDFramebuffer` Stage 2 scanout / DMA blit submission so `WindowServer`
     and Metal `CAMetalLayer` apps can composite without touching private
     `IOAcceleratorFamily2`.
3. **Contingency Check (Option A vs Option B)**:
   - During Stage 2 WindowServer bring-up on a dev APFS volume, verify whether
     `SkyLight` / `CoreDisplay` / `IOSurface.kext` accept standalone
     `IOAccelerator` surface user clients (`type = 0` / `0x20`), or whether
     `CoreDisplay` / `IOPresentment` requires internal `IOAcceleratorFamily2`
     kernel-to-kernel callbacks (`IOAccelDisplayPipe`). If any Apple kernel
     caller requires `IOGraphicsAccelerator2`, only the surface/display-pipe
     bridge shifts to Option B while keeping `NVDCore` and `NVDMetal.bundle`
     intact.
