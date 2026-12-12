# Milestone M2: Shared RM uAPI (`nvd-uapi`), `librmapi`, and `nvd-smi`

This document summarizes the userspace RM ABI implementation for `nvdriver-macos`, how `kernel/kext/NVDCore` wires `NVDUserClient` to `nvd-uapi`, and the offline/unit verification results.

---

## 1. Crate Layout

| Crate | Path | `no_std` | Purpose |
|---|---|---|---|
| `nvd-uapi` | [`userspace/rmapi/nvd-uapi`](file:///Volumes/Data/Projects/nvdriver-macos/userspace/rmapi/nvd-uapi/Cargo.toml) | **Yes** (`default = []`) | Shared `#[repr(C)]` `NVDUserClient` selectors (`0..=14`), `NvStatus`, wire structs, `clientMemoryForType` cookies, class alloc & RM control codecs, compile-time size/alignment/offset assertions. Zero external dependencies. |
| `librmapi` | [`userspace/rmapi/librmapi`](file:///Volumes/Data/Projects/nvdriver-macos/userspace/rmapi/librmapi/Cargo.toml) | No (`std`) | `RmTransport` trait, `IokitTransport` (`#[cfg(target_os = "macos")]` targeting `"NVDCore"`), `MockTransport` (RTX 2060 TU106 `10de:1f08`), safe `RmSession`, and optional C ABI (`nvd_rm_*`, `default = ["cabi"]`). |
| `nvd-smi` | [`userspace/tools/nvd-smi`](file:///Volumes/Data/Projects/nvdriver-macos/userspace/tools/nvd-smi/Cargo.toml) | No (`std`) | CLI reporting GPU name, PCI ID, arch/chip, VRAM, clocks, temperature, power, and utilization (`--mock`, `--json`, and live `NVDCore` mode). |

---

## 2. Wire ABI Summary (`nvd-uapi`)

All wire layouts derive from [`docs/RM-UAPI.md`](file:///Volumes/Data/Projects/nvdriver-macos/docs/RM-UAPI.md), [`core/nv-core-abi`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core-abi/src/lib.rs), and [`core/nv-core`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs) with compile-time `size_of`, `align_of`, and `core::mem::offset_of!` assertions in [`wire.rs`](file:///Volumes/Data/Projects/nvdriver-macos/userspace/rmapi/nvd-uapi/src/wire.rs), [`classes.rs`](file:///Volumes/Data/Projects/nvdriver-macos/userspace/rmapi/nvd-uapi/src/classes.rs), and [`controls.rs`](file:///Volumes/Data/Projects/nvdriver-macos/userspace/rmapi/nvd-uapi/src/controls.rs).

### 2.1 `NvdSelector` Table (`NVDUserClient::externalMethod`)

| Sel | Variant | Wire Header | Payload / Scalar Contract | Linux `NV_ESC_*` Equivalent |
|---:|---|---|---|---|
| `0` | `OpenClient` | — -> `CardInfo[N]` (`72 * N` B) | Queries discovered GPUs (`PCI`, BAR0/BAR1 bases/sizes, `gpu_id`). | `0xc8` (`CARD_INFO`) + `0xda` (`WAIT_OPEN_COMPLETE`) |
| `1` | `NegotiateVersion` | `RmApiVersion` (72 B) | Sends `"580.178.04"`; kernel returns reply/version. | `0xd2` (`CHECK_VERSION_STR`) |
| `2` | `RmAlloc` | `RmAlloc` (`NVOS64`, 48 B, `status @ +40`) | If `params.len() + 48 <= 4096`, sends `[RmAlloc(48) \|\| params]` inline via `IOConnectCallMethod` (`scalarInput[0] = params.len()`). If `> 4096 B`, sends 48 B header with `params` set to user VA. | `0x2b` (`RM_ALLOC`) / `0x28` (`RM_ALLOC_OBJECT`) |
| `3` | `RmFree` | `RmFree` (`NVOS00`, 16 B, `status @ +12`) | Synchronous struct in/out. | `0x29` (`RM_FREE`) |
| `4` | `RmControl` | `RmControl` (`NVOS54`, 32 B, `status @ +28`) | `scalarInput[0] = params.len()`, `scalarInput[1] = nested_hint`. Same `<= 4096 B` inline `[RmControl(32) \|\| params]` vs `> 4096 B` OOL VA rule (`params` pointer). | `0x2a` (`RM_CONTROL`) |
| `5` | `RmMapMemory` | `RmMapMemory` (`NVOS33`, 56 B, `status @ +40`) | Struct in/out + `4` output scalars (`RmMapMemoryScalars`): `[map_cookie, address_key, actual_len, out_flags]`. Caller immediately calls `IOConnectMapMemory64(conn, map_cookie, mach_task_self(), ...)`. | `0x4e` (`RM_MAP_MEMORY`) + `mmap` |
| `6` | `RmUnmapMemory` | `RmUnmapMemory` (`NVOS34`, 32 B, `status @ +24`) | Drops client `IOMemoryMap` and notifies `ControlNode`. | `0x4f` (`RM_UNMAP_MEMORY`) |
| `7` | `RmMapMemoryDma` | `RmMapMemoryDma` (`NVOS46`, 64 B, `status @ +56`) | Programs GPU MMU V2 page tables; returns mapped GPU VA in `dma_offset`. | `0x57` (`RM_MAP_MEMORY_DMA`) |
| `8` | `RmUnmapMemoryDma` | `RmUnmapMemoryDma` (`NVOS47`, 48 B, `status @ +40`) | Unmaps GPU VA range. | `0x58` (`RM_UNMAP_MEMORY_DMA`) |
| `9` | `RmDupObject` | `RmDupObject` (`NVOS55`, 28 B, `status @ +24`) | Cross-client RM object import/duplication. | `0x34` (`RM_DUP_OBJECT`) |
| `10` | `RmShareObject` | `RmShareObject` (`NVOS57`, 24 B, `status @ +20`) | Cross-client sharing policy (`RsSharePolicy`). | `0x35` (`RM_SHARE`) |
| `11` | `AllocOsEvent` | `AllocOsEvent` (16 B, `status @ +12`) | Returns `os_event_id` in `fd` slot (`+8`). | `0xce` (`ALLOC_OS_EVENT`) |
| `12` | `FreeOsEvent` | `FreeOsEvent` (16 B, `status @ +12`) | Releases `os_event_id`. | `0xcf` (`FREE_OS_EVENT`) |
| `13` | `RmGetEventData` | `RmGetEventData` (`NVOS41`, 16 B, `status @ +12`) | Drains queued event payload (`p_event` points to user buffer). | `0x52` (`RM_GET_EVENT_DATA`) |
| `14` | `StageFirmware` | `scalarInput[0] = total_size` | Privileged M1 firmware staging helper. | macOS-only |

### 2.2 `clientMemoryForType` Cookies & Key Class/Control Sizes

- `NvdMemoryCookie::MapSlot(1..=0x7fff_ffff)`: dynamic per-client slot armed by selector `5` (`RmMapMemory`).
- `NvdMemoryCookie::EventQueue` (`0x8000_0001`): maps the shared `IODataQueue` notification ring.
- `map_out_flags`: `CACHE_DEFAULT` (`0`), `CACHE_WRITECOMBINE` (`1`), `CACHE_INHIBIT` (`2`), `READ_ONLY` (`1 << 2`), `APERTURE_VRAM` (`1 << 3`), `APERTURE_REG` (`1 << 4`).
- Key parameter struct sizes verified at compile time:
  - `RmAlloc21` = 32 B (`status @ +28`, verified against [`node.rs:349`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L349))
  - `Nv0080AllocParams` = 56 B, `Nv2080AllocParams` = 4 B, `NvVaspaceAllocParams` = 56 B, `NvMemoryAllocParams` = 128 B
  - `NvChannelGroupAllocParams` = 20 B, `NvChannelAllocParams` = 368 B (R580 native layout), `NvEventOsEventParams` = 24 B
  - `CtrlGpuNameString` (`0x2080_0110`) = 132 B, `CtrlGpuShortNameString` (`0x2080_0118`) = 64 B, `CtrlMcArchInfo` (`0x2080_1701`) = 16 B, `CtrlBusPciInfo` (`0x2080_1801`) = 16 B, `CtrlFbGetInfoV2` (`0x2080_1303`) = 1028 B (`65 * 16` max, capped at 32 entries)
  - `CtrlThermalSystemExecuteV2` (`0x2080_050d`) = 1432 B, `CtrlPmgrPwrMonitorGetStatus` (`0x2080_a613`) = 16,916 B (> 4 KiB OOL path), `CtrlClkGetInfoV2` (`0x2080_1022`) = 1544 B, `CtrlPerfGetSampledUsageInfo` (`0x2080_2040`) = 1168 B

### 2.3 C ABI Exports (`librmapi::cabi`)

`nvd_rm_open_live`, `nvd_rm_open_mock`, `nvd_rm_close`, `nvd_rm_card_info`, `nvd_rm_negotiate_version`, `nvd_rm_alloc`, `nvd_rm_free`, `nvd_rm_control`, `nvd_rm_map_memory`, `nvd_rm_unmap_memory`, `nvd_rm_map_memory_dma`, `nvd_rm_unmap_memory_dma`, `nvd_rm_dup_object`, `nvd_rm_share_object`, `nvd_rm_alloc_os_event`, `nvd_rm_free_os_event`, `nvd_rm_get_event_data`.

---

## 3. Wiring `kernel/kext/NVDCore` (`NVDUserClient`) to `nvd-uapi`

When wiring `NVDUserClient` in `kernel/`:

1. **Depend on `nvd-uapi` cleanly in `kernel/nv-xnu`**: add `nvd-uapi = { path = "../../userspace/rmapi/nvd-uapi", default-features = false }` to `kernel/nv-xnu/Cargo.toml` (`#![no_std]`, zero dependencies).
2. **Route `NVDUserClient::externalMethod(uint32_t selector, ...)`**:
   - Dispatch `NvdSelector::try_from(selector)` (`0..=14`) into `nv-xnu` Rust FFI entry points.
   - **Selectors `2` (`RmAlloc`) and `4` (`RmControl`)**: check `structureInputSize`:
     - If `structureInputSize > core::mem::size_of::<Header>()` (inline pack `<= 4096 B`), slice the trailing bytes `[Header .. structureInputSize]` as the RM `params` buffer and write mutated bytes back to `structureOutput[Header ..]`.
     - If `structureInputSize == core::mem::size_of::<Header>()` and `Header.params_size > 0` (OOL path for > 4 KiB params such as `0x2080_a613` `16,916 B`), map `[Header.params .. +params_size]` via `IOMemoryDescriptor::withAddressRange(header.params, len, kIODirectionInOut, fOwningTask)` in C++, `prepare()`, copy into kernel scratch buffer, invoke `nv_core::rmapi::ControlNode`, and copy back on `NV_OK` (`+ always copy updated header with status`).
   - **Nested list pointers (`ControlNode::nested_plan`)**: for the 19 variable-list controls (such as `0x2080_0101` `GPU_GET_INFO`), `NVDUserClient` maps each nested user VA described by `nested_plan` from `fOwningTask` via `IOMemoryDescriptor::withAddressRange`.
3. **Wire `NvdSelector::RmMapMemory` (`5`) + `clientMemoryForType`**:
   - Call `ControlNode` (`0x4e`) to resolve backing (`System`, `Video` BAR1 range, `Register` BAR0 doorbell/USERD).
   - Allocate a per-client cookie in `1..=NVD_MEM_COOKIE_MAX` (`0x7fff_ffff`), wrap the backing in an `IOBufferMemoryDescriptor` or `IOSubMemoryDescriptor`, record `(cookie, address_key, descriptor, iokit_options)` in `NVDUserClient`, and return `[cookie, address_key, actual_len, out_flags]` in `scalarOutput[0..4]`.
   - `NVDUserClient::clientMemoryForType(type, options, memory)` decodes `NvdMemoryCookie::from_raw(type)`: `MapSlot(cookie)` returns the armed `IOMemoryDescriptor` and sets `kIOMapReadOnly` / `kIOMapWriteCombineCache` / `kIOMapInhibitCache`; `EventQueue` (`NVD_MEM_TYPE_EVENT_QUEUE = 0x8000_0001`) returns the `IOSharedDataQueue` descriptor.
   - `NvdSelector::RmUnmapMemory` (`6`) revokes matching `IOMemoryMap` handles by `address_key` and forwards to `ControlNode`.
4. **Events (`registerNotificationPort` + selectors `11..=13`)**:
   - `NVDUserClient::registerNotificationPort` handles `type == NVD_NOTIFY_TYPE_EVENT` (`0`) and stores the Mach port / `IODataQueue` wake target.
   - `AllocOsEvent` / `FreeOsEvent` assign integer `os_event_id` keys passed to `ControlNode::event_table`.

---

## 4. Verification Commands & Observed Results

All checks ran cleanly on macOS Tahoe 26 (`x86_64`) with `CARGO_TARGET_DIR=$HOME/nvd-build/rmapi` and zero compiler warnings.

1. **`nvd-uapi` `#![no_std]` compilation check**:
   ```zsh
   cd /Volumes/Data/Projects/nvdriver-macos/userspace/rmapi/nvd-uapi
   CARGO_TARGET_DIR="$HOME/nvd-build/rmapi" cargo check --no-default-features
   # -> Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.01s (exit 0)
   ```

2. **`userspace/rmapi` workspace tests (`nvd-uapi` + `librmapi`)**:
   ```zsh
   cd /Volumes/Data/Projects/nvdriver-macos/userspace/rmapi
   CARGO_TARGET_DIR="$HOME/nvd-build/rmapi" cargo test
   # nvd-uapi: 4 passed; 0 failed (wire_headers_roundtrip, selectors_cover_0_through_14, alloc_and_ctrl_params_roundtrip, memory_cookie_encoding)
   # librmapi: 4 passed; 0 failed (cabi_mock_smoke, mock_events_dup_share_and_errors, mock_session_hierarchy_and_telemetry, mock_memory_cpu_and_dma_map_lifecycle)
   ```

3. **`userspace/tools/nvd-smi` tests**:
   ```zsh
   cd /Volumes/Data/Projects/nvdriver-macos/userspace/tools/nvd-smi
   CARGO_TARGET_DIR="$HOME/nvd-build/rmapi" cargo test
   # nvd-smi: 4 passed; 0 failed (cli_arg_parsing, json_escape_handles_special_chars, mock_json_output_is_well_formed, mock_table_output_contains_expected_rtx2060_fields)
   ```

4. **`nvd-smi --mock` execution**:
   ```text
   +------------------------------------------------------------------------------------------------------+
   | NVD-SMI 0.1.0      Driver Version: 580.178.04     Transport: mock                                    |
   +------------------------------------------------------------------------------------------------------+
   | GPU Name                     Arch (Chip)     PCI ID     Bus-Id        Temp   Power Usage / Cap       |
   +------------------------------------------------------------------------------------------------------+
   | 0   NVIDIA GeForce RTX 2060  Turing (TU106)  10de:1f08  0000:01:00.0  42C    18.50W / 160.00W        |
   |     VRAM: 160MiB / 6144MiB   Clocks: GPC 1365 MHz | Mem 7000 MHz   Util: GPU 3% | Mem 5%             |
   +------------------------------------------------------------------------------------------------------+
   ```

5. **`nvd-smi --mock --json` execution**:
   ```json
   {
     "driver_version": "580.178.04",
     "mode": "mock",
     "gpus": [
       {
         "index": 0,
         "name": "NVIDIA GeForce RTX 2060",
         "short_name": "TU106",
         "arch": "Turing",
         "arch_code": "0x160",
         "implementation": "0x6",
         "pci_id": "10de:1f08",
         "bus_id": "0000:01:00.0",
         "vram_total_mib": 6144,
         "vram_used_mib": 160,
         "vram_free_mib": 5984,
         "vram_bus_width_bits": 192,
         "bar1_mib": 256,
         "temperature_c": 42,
         "power_draw_w": 18.50,
         "power_limit_w": 160.00,
         "clock_graphics_mhz": 1365,
         "clock_memory_mhz": 7000,
         "util_gpu_pct": 3,
         "util_mem_pct": 5
       }
     ]
   }
   ```

6. **Live mode graceful fallback when `NVDCore` is not loaded**:
   ```zsh
   CARGO_TARGET_DIR="$HOME/nvd-build/rmapi" cargo run --quiet --manifest-path /Volumes/Data/Projects/nvdriver-macos/userspace/tools/nvd-smi/Cargo.toml
   # stderr:
   # nvd-smi: NVDCore kernel driver is not loaded (no IOKit service matched "NVDCore").
   # Hint: load NVDCore.kext when ready, or run `nvd-smi --mock` for offline verification.
   # exit=1
   ```

---

## 5. ABI Edge Cases to Double-Check During Kernel Integration

1. **Inline vs OOL dispatch on `RmAlloc` / `RmControl`**: `IokitTransport` packs `[Header || params]` inline whenever total length `<= 4096 B` (`IOKIT_MAX_INLINE_STRUCT`) and leaves `header.params` as the user VA when `total > 4096 B`. `NVDUserClient` must distinguish the two by checking `structureInputSize > sizeof(Header)` vs `structureInputSize == sizeof(Header) && header.params_size > 0`.
2. **R580 vs R620 control/alloc struct sizes**: `nvd-uapi` targets the native R580 (`580.178.04`) layout (`CtrlGpuNameString` = 132 B, `NvChannelGroupAllocParams` = 20 B, `NvChannelAllocParams` = 368 B). If Mesa/NVK negotiates an R620 version string (`620.x`) via `NegotiateVersion`, `ControlNode` adjusts `0x2080_0110` to 68 B and channel alloc to 376 B.
3. **`RmMapMemory` address key vs `IOConnectMapMemory64` task VA**: `IokitTransport::map_memory` uses the kernel-returned `address_key` scalar (`out_scalars[1]`) inside `RmUnmapMemory::p_linear_address` while returning the process `mach_vm_address_t` from `IOConnectMapMemory64` to the caller (`MappedMemory::ptr`). `NVDUserClient` should index pending/active `IOMemoryMap` entries by that `address_key` (or normalize both `address_key` and task VA on unmap).
4. **Nested pointer copy-out for variable-list controls**: `ControlNode::nested_plan` handles 19 `NV_ESC_RM_CONTROL` commands whose `params` contain embedded 64-bit user pointers (e.g. `0x2080_0101`); `NVDUserClient` must prepare `IOMemoryDescriptor` ranges for those nested pointers using `fOwningTask`.
