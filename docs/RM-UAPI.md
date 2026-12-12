# NVIDIA RM Userspace ABI (`rmapi`) & macOS `IOUserClient` Design

This document details the Linux RM userspace ABI (`NV_ESC_*` ioctls, nested pointer copies, events, and `mmap`) implemented across `core/` and `reference/nvdriver`, classifies each call for a **Metal/Vulkan-style UMD** vs **CUDA/UVM**, and specifies the equivalent macOS **`NVDUserClient` (`IOUserClient`)** external method and memory-mapping design.

---

## 1. Linux Kernel RM UAPI Architecture

### 1.1 Device Nodes & `nv_rs_xfer` Envelope

Userspace opens two distinct device node classes (`core/nv-core/src/rmapi/escape.rs:38-44`, `rmapi_node.c`):
1. **Control node** (`/dev/nvidiactl`, minor 255 -> `control_node = true`, `context->gpu < 0`): owns client creation (`0x41`), device/subdevice allocation (`0x80`/`0x2080`), channels, VASpaces, memory allocation, controls, card inventory, version negotiation, and FD attachment.
2. **GPU device node** (`/dev/nvidiaN`, minor `0..31` -> `control_node = false`): grants GPU access permission (verified by `nv_rs_rmapi_match_gpu` scanning `current->files` for class `0x80` allocs — [`rmapi_node.c:8447-8448`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/kernel-open/nvidia/rmapi_node.c#L8447-L8448)), serves legacy `0x27` memory alloc, NUMA queries, and carries `NV_ESC_REGISTER_FD` targets or `mmap` descriptor files.

All ioctls share magic `'F'` (`0x46`), direction `_IOC_READ | _IOC_WRITE` ([`ioctl_policy.h:33`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/kernel-open/nvidia/ioctl_policy.h#L33)):
- **Direct ioctl**: `_IOC_NR(cmd)` is the escape number (`NV_ESC_*`), `_IOC_SIZE(cmd)` is the top-level parameter block byte length.
- **Large XFER envelope** (`NV_RS_XFER_CMD = 211` = `0xd3`, `sizeof = 16 B` [`IoctlXfer`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core-abi/src/lib.rs#L173-L188), `NV_RS_OUTER_MAX = 16384`): carries `{ cmd: u32, size: u32, ptr: u64 }` when `_IOC_SIZE` exceeds kernel ioctl bit-width or varies dynamically (e.g., `NV_ESC_CARD_INFO`).

### 1.2 Three-Level Copy Model & Node Locking

In [`nv_rs_rmapi_ioctl`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/kernel-open/nvidia/rmapi_node.c#L8372-L8646):
1. **Top block** (`top`, max 96 B stack / `kmalloc`, e.g. `NVOS54_PARAMETERS`, `NVOS64_PARAMETERS`).
2. **Parameter buffer** (`params`, pointed to by `NvP64 params` at `top+16`):
   - Size determined by [`ControlNode::prepare_alloc_stateless`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L690) (for `0x2b`, lockless except 368/376 B channel alloc) or [`ControlNode::prepare_with_file_owner`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L711) (for `0x2a`, under `nv_rs_rmapi_lock`). Cap: `MAX_PARAMS`.
3. **Nested list buffers** (`nested`, pointed to inside `params` for 19 variable-list `NV_ESC_RM_CONTROL` commands): decoded by [`ControlNode::nested_plan`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L817-L964) (`0x80170d` `GET_CHANNELLIST`, `0x2080_0101` `GPU_GET_INFO`, `0x2080_0123` `GET_ENGINES`, `0x2080_0124` `GET_ENGINE_CLASSLIST`, `0x80_1104` `GR_GET_INFO`, `{GR,FB,HOST,FIFO,NVDEC}_GET_CAPS`, etc.).
4. **Execution** (`ControlNode::execute_full_impl` under `nv_rs_rmapi_lock`): `top` + `params` + `nested` + up to 3 `UserWrites` copied back unconditionally for `top` (carrying `NvStatus`), and on success for `params`/`nested`.

---

## 2. Complete `NV_ESC_*` Escape Table & ABI Classification

**Legend — Target Consumer Category**:
- **Vulkan/Metal Core UMD**: Required by clean-room user-space graphics/compute driver (`nvk`/`NVDAccel` Metal/Vulkan UMD).
- **CUDA/UVM-Only**: Only used by NVIDIA binary `libcuda.so` / `nvidia-uvm`.
- **Admin/NVML/Legacy**: Telemetry (`nvidia-smi`), legacy X11/OpenGL (`NVOS02`/`NVOS32`), or display modesetting (`nvidia-modeset`).

### 2.1 Open Kernel Interface & Node Escapes (`0xc8`–`0xda`)

| Escape | Name | Node | Wire Struct & Size | Source Locations | Classification |
|---|---|---|---|---|---|
| `0xc8` (`200`) | `NV_ESC_CARD_INFO` | Control | `CardInfo[N]`, **72 B/card** (up to 32 = 2,304 B): `{ valid(4), PciInfo(12), gpu_id(4), irq(4), reg_addr(8), reg_size(8), fb_addr(8), fb_size(8), minor(4), dev_name[10](10), pad(2) }` | [`core/nv-core-abi/src/lib.rs:212-260`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core-abi/src/lib.rs#L212-L260), [`node.rs:4092`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L4092) | **Vulkan/Metal Core UMD** (discovery: BDF, BAR0/BAR1 phys, `gpu_id`, `minor`). |
| `0xc9` (`201`) | `NV_ESC_REGISTER_FD` | Any | `RegisterFd`, **4 B**: `{ ctl_fd: i32 }` | [`core/nv-core-abi/src/lib.rs:416-425`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core-abi/src/lib.rs#L416-L425), [`escape.rs:100`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/escape.rs#L100), [`rmapi_node.rs:5288`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/rmapi_node.rs#L5288) | **Linux-specific** (binds device/mapping fd to `/dev/nvidiactl` client owner; obsolete in single `IOUserClient`). |
| `0xce` (`206`) | `NV_ESC_ALLOC_OS_EVENT` | Any | `AllocOsEvent`, **16 B**: `{ hClient(4), hDevice(4), fd(4), Status(4) }` | [`core/nv-core-abi/src/lib.rs:274-292`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core-abi/src/lib.rs#L274-L292), [`node.rs:4122`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L4122) | **Vulkan/Metal Core UMD** (registers event queue; map to Mach port on XNU). |
| `0xcf` (`207`) | `NV_ESC_FREE_OS_EVENT` | Any | `FreeOsEvent`, **16 B**: `{ hClient(4), hDevice(4), fd(4), Status(4) }` | [`core/nv-core-abi/src/lib.rs:294-312`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core-abi/src/lib.rs#L294-L312), [`node.rs:4140`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L4140) | **Vulkan/Metal Core UMD** |
| `0xd1` (`209`) | `NV_ESC_STATUS_CODE` | Control | `StatusCode`, **12 B**: `{ domain(4), bus(1), slot(1), pad(2), status(4) }` | [`core/nv-core-abi/src/lib.rs:321-337`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core-abi/src/lib.rs#L321-L337), [`node.rs:4311`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L4311) | **Admin/NVML** (probe adapter open state). |
| `0xd2` (`210`) | `NV_ESC_CHECK_VERSION_STR` | Control | `RmApiVersion`, **72 B**: `{ cmd(4), reply(4), versionString[64] }` | [`core/nv-core-abi/src/lib.rs:346-364`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core-abi/src/lib.rs#L346-L364), [`node.rs:635,4109`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L635) | **Optional on UMD** (required if running upstream Mesa NVK unchanged against `580.x` vs `620.x`; selects R580 vs R620 struct sizes). |
| `0xd3` (`211`) | `NV_ESC_IOCTL_XFER_CMD` | Any | `IoctlXfer`, **16 B**: `{ cmd(4), size(4), ptr(8) }` | [`core/nv-core-abi/src/lib.rs:173-188`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core-abi/src/lib.rs#L173-L188), `ioctl_policy.h` | **Linux ioctl envelope** (unneeded in `IOConnectCallMethod` / struct). |
| `0xd4` (`212`) | `NV_ESC_ATTACH_GPUS_TO_FD` | Control | `[u32; N]` (up to 32 `gpu_id`s = **4..128 B**) | [`system.rs:23`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/system.rs#L23), [`node.rs:4095,5008`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L5008) | **CUDA/UVM & Control** (pins GPUs open until fd closes). |
| `0xd5` (`213`) | `NV_ESC_QUERY_DEVICE_INTR` | Device | `QueryDeviceIntr`, **8 B**: `{ intrStatus(4), status(4) }` | [`core/nv-core-abi/src/lib.rs:373-387`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core-abi/src/lib.rs#L373-L387), [`rmapi_node.c:8419`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/kernel-open/nvidia/rmapi_node.c#L8419) | **Admin/NVML/Fault** |
| `0xd6` (`214`) | `NV_ESC_SYS_PARAMS` | Control | `SysParams`, **8 B**: `{ memblock_size: u64 }` | [`core/nv-core-abi/src/lib.rs:396-407`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core-abi/src/lib.rs#L396-L407), [`system.rs:517`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/system.rs#L517) | **CUDA/UVM-Only** (Linux memory block size for NUMA/ATS). |
| `0xd7` (`215`) | `NV_ESC_NUMA_INFO` | Device | `nv_ioctl_numa_info_t`, **560 B** (`0x230`) | [`system.rs:547-563`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/system.rs#L547-L563), [`node.rs:4103`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L4103) | **CUDA/UVM-Only** (`nid = -1`, disabled on x86_64). |
| `0xd8` (`216`) | `NV_ESC_SET_NUMA_STATUS` | Device | `nv_ioctl_set_numa_status_t`, **4 B** | [`rmapi_node.c:8423`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/kernel-open/nvidia/rmapi_node.c#L8423) | **CUDA/UVM-Only** |
| `0xd9` (`217`) | `NV_ESC_EXPORT_TO_DMABUF_FD` | Control | `ExportDmaBuf`, **2,608 B**: `{ fd(4), hClient(4), ..., totalSize(8), ..., hObjects[128], offsets[128], sizes[128], status(4) }` | [`core/nv-core-abi/src/lib.rs:440-481`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core-abi/src/lib.rs#L440-L481), [`rmapi_node.c:8280-8370`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/kernel-open/nvidia/rmapi_node.c#L8280-L8370) | **Vulkan/Metal Cross-Process Sharing** (`IOSurface` / Mach port on macOS instead of Linux `dma_buf` fd). |
| `0xda` (`218`) | `NV_ESC_WAIT_OPEN_COMPLETE` | Any | `WaitOpenComplete`, **8 B**: `{ rc: i32, adapterStatus: u32 }` | [`core/nv-core-abi/src/lib.rs:490-504`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core-abi/src/lib.rs#L490-L504), [`system.rs:534`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/system.rs#L534) | **Vulkan/Metal Core UMD** (synchronous on nvdriver -> `0, 0`). |

### 2.2 Core RM Escapes (`_nv000800rm`, `0x27`–`0x5f`)

All sizes, node rules, and thunks are verified against [`escape::RULES`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/escape.rs#L77-L102) and [`core/nv-core-abi/src/lib.rs`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core-abi/src/lib.rs):

| Escape | Name | Node | Wire Struct & Size | `status` Off | Source (`core/`) | Classification |
|---|---|---|---|---|---|---|
| **`0x27`** | `NV_ESC_RM_ALLOC_MEMORY` | Device | `NVOS02_PARAMETERS_WITH_FD`, **56 B** (`0x38`): `{ hRoot, hObjectParent, hObjectNew, hClass, flags, pMemory(8), limit(8), fd(4), status(4)... }` | `+0x34` / `+0x28` kernel | [`node.rs:3375,4329`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L3375) | **Legacy/GL compat** (`0x3e` sys, `0x3f` BAR0, `0x40` vid, `0x70` dynamic, `0x71` OS desc). Prefer `0x2b` `NV_ESC_RM_ALLOC` in new UMD! |
| **`0x28`** | `NV_ESC_RM_ALLOC_OBJECT` | Control | `NVOS05_PARAMETERS`, **20 B** (`0x14`): `{ hRoot, hObjectParent, hObjectNew, hClass, status }` | `+0x10` | [`node.rs:4381`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L4381) | **Vulkan/Metal Core UMD** (param-less RM object alloc, e.g. Sync/Channel subobjects; or use `0x2b` with null `pAllocParms`). |
| **`0x29`** | `NV_ESC_RM_FREE` | Control | `RmFree` (`NVOS00_PARAMETERS`), **16 B** (`0x10`): `{ hRoot(4), hObjectParent(4), hObjectOld(4), status(4) }` | `+0x0c` | [`nv-core-abi:608-626`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core-abi/src/lib.rs#L608-L626), [`node.rs:4244`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L4244) | **Vulkan/Metal Core UMD** |
| **`0x2a`** | `NV_ESC_RM_CONTROL` | Control | `RmControl` (`NVOS54_PARAMETERS`), **32 B** (`0x20`): `{ hClient(4), hObject(4), cmd(4), flags(4), params(NvP64), paramsSize(4), status(4) }` + nested pointers | `+0x1c` | [`nv-core-abi:513-536`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core-abi/src/lib.rs#L513-L536), [`node.rs:4492`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L4492) | **Vulkan/Metal Core UMD** (capabilities, GPU/GR/FIFO queries, VA info, CE info, Unix FD export `0x3d05..0x3d0c`, channel schedule `0xa06f_0114`). |
| **`0x2b`** | `NV_ESC_RM_ALLOC` | Control (Event classes `0x05`/`0x78`/`0x79`/`0x7e`: Any; Client `0`/`1`/`0x41` rewritten -> `0x41`: Control) | `NVOS21` **32 B** (`0x20`) or `RmAlloc` (`NVOS64`) **48 B** (`0x30`): `{ hRoot, hObjectParent, hObjectNew, hClass, pAllocParms(NvP64), [pRightsRequested(NvP64), paramsSize, flags], status }` | `+0x1c` (`0x20`) / `+0x28` (`0x30`) | [`nv-core-abi:545-597`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core-abi/src/lib.rs#L545-L597), [`node.rs:4175`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L4175) | **Vulkan/Metal Core UMD** (primary allocation path for client, device, subdevice, VASpace, TSG, Channel, Compute/3D/CE engines, PhysMem `0x3e`/`0x40`, VirtMem `0x70`, Doorbell `0xc461`, Events `0x79`). |
| `0x32`/`0x33`/`0x37`/`0x38`/`0x39` | `RM_CONFIG_{GET,SET,_EX}`, `I2C_ACCESS` | Device | 20 / 24 / 32 B | — | [`escape.rs:82-88`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/escape.rs#L82-L88), [`node.rs:4463`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L4463) | **Legacy** (`NV_ERR_NOT_SUPPORTED`). |
| **`0x34`** | `NV_ESC_RM_DUP_OBJECT` | Control | `NVOS55_PARAMETERS`, **28 B** (`0x1c`): `{ hClient, hParent, hObject, hClientSrc, hObjectSrc, flags, status }` | `+0x18` | [`escape.rs:84`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/escape.rs#L84), [`node.rs:4322`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L4322) | **Vulkan/Metal Core UMD** (cross-client handle import/dup, external memory). |
| **`0x35`** | `NV_ESC_RM_SHARE` | Control | `NVOS57_PARAMETERS`, **24 B** (`0x18`): `{ hClient, hObject, rsAccessShare, status }` | `+0x14` | [`escape.rs:85`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/escape.rs#L85), [`node.rs:4323`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L4323) | **Vulkan/Metal Core UMD** (share policy for `DUP_OBJECT`). |
| `0x41` | `NV_ESC_RM_IDLE_CHANNELS` | Control | `NVOS30_PARAMETERS`, **56 B** (`0x38`) | `+0x30` | [`escape.rs:89`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/escape.rs#L89), [`node.rs:4427`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L4427) | **Admin/Legacy** |
| `0x4a` | `NV_ESC_RM_VID_HEAP_CONTROL` | Control | `NVOS32_PARAMETERS`, **184 B** (`0xb8`) | `+0x14` | [`node.rs:3041,4406`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L3041) | **Legacy/GL compat** (old VRAM heap escape; modern NVK uses `0x2b` `0x3e`/`0x40`/`0x70`). |
| `0x4d` | `NV_ESC_RM_ACCESS_REGISTRY` | Control | `NVOS38_PARAMETERS`, **72 B** (`0x48`) | `+0x40` | [`node.rs:4418`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L4418) | **Admin/Legacy** (`OBJECT_NOT_FOUND`). |
| **`0x4e`** | `NV_ESC_RM_MAP_MEMORY` | Control | `NVOS33_PARAMETERS` (+ `fd`), **56 B** (`0x38`): `{ hClient(4), hDevice(4), hMemory(4), pad(4), offset(8), length(8), pLinearAddress(8), status(4), flags(4), fd(4) }` | `+0x28` | [`node.rs:1240-1495`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L1240-L1495) | **Vulkan/Metal Core UMD** (CPU map of VRAM BAR1, sysmem BOs, Channel USERD, Doorbell `0xc461`). |
| **`0x4f`** | `NV_ESC_RM_UNMAP_MEMORY` | Control | `NVOS34_PARAMETERS`, **32 B** (`0x20`): `{ hClient(4), hDevice(4), hMemory(4), pad(4), pLinearAddress(8), status(4), flags(4) }` | `+0x18` | [`node.rs:1500`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L1500) | **Vulkan/Metal Core UMD** |
| **`0x52`** | `NV_ESC_RM_GET_EVENT_DATA` | Control | `NVOS41_PARAMETERS`, **16 B** (`0x10`): `{ pEvent(8), MoreEvents(4), status(4) }` | `+0x0c` | [`escape.rs:94` / `rmapi_node.c:8431`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/kernel-open/nvidia/rmapi_node.c#L8431) | **Vulkan/Metal Core UMD** (drains queued OS event payload). |
| `0x54`/`0x59` | `ALLOC_CONTEXT_DMA2` / `BIND_CONTEXT_DMA` | Control | **56 B** (`0x38`) / **16 B** (`0x10`) | `+0x30` / `+0x0c` | [`node.rs:4429,4441`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L4429) | **Legacy/Display** |
| **`0x57`** | `NV_ESC_RM_MAP_MEMORY_DMA` | Control | `NVOS46_PARAMETERS`, **64 B** (`0x40`): `{ hClient(4), hDevice(4), hDma(4), hMemory(4), offset(8), length(8), flags(4), flags2(4), kindOverride(4), dmaOffset(8), status(4) }` | `+0x38` | [`node.rs:1576-1850`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L1576-L1850) | **Vulkan/Metal Core UMD** (maps physical `hMemory` into GPU VA `hDma` / VASpace). |
| **`0x58`** | `NV_ESC_RM_UNMAP_MEMORY_DMA` | Control | `NVOS47_PARAMETERS`, **48 B** (`0x30`) | `+0x28` | [`node.rs:4327`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L4327) | **Vulkan/Metal Core UMD** (GPU VA unmap). |
| `0x5e` | `UPDATE_DEVICE_MAPPING_INFO` | Control | `NVOS56_PARAMETERS`, **40 B** (`0x28`) | `+0x20` | [`node.rs:1553`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L1553) | **Legacy/Fork** (`mremap` VA update). |
| `0x5f` | `LOCKLESS_DIAGNOSTIC` | Control | `15,412 B` (`0x3c34`) | `+0x04` | [`node.rs:4476`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L4476) | **Admin-only** |
| Control cmds `0x3d05..0x3d0c` | `OS_UNIX_{EXPORT,IMPORT}_OBJECT*` | Control | `NV_ESC_RM_CONTROL` (`params` payload) | `+0x1c` (in `NVOS54`) | [`node.rs:4527-4536`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L4527-L4536) | **Vulkan/Metal External Memory** (FD handle sharing; map to Mach port / `IOSurface` ID on XNU). |

> **Key RM Object Classes for TU106 Vulkan/Metal UMD** (allocated via `0x2b` `NV_ESC_RM_ALLOC`):
> - `0x41` Root Client (`NV01_ROOT_CLIENT`), `0x80` Device (`NV01_DEVICE_0`), `0x2080` Subdevice (`NV20_SUBDEVICE_0`)
> - `0x90f1` VASpace (`FERMI_VASPACE_A`), `0xc461` Turing Usermode (`TURING_USERMODE_A` — MMIO doorbell `workSubmitToken`)
> - `0xa06c` TSG (`KEPLER_CHANNEL_GROUP_A`), `0xc46f` Channel (`TURING_CHANNEL_GPFIFO_A` — returns USERD offset/size), `0xde` RUSD / `0x79` Event (`NV01_EVENT_OS_EVENT`)
> - Engines on TU106 ([chip_arch.rs](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/gpu/chip_arch.rs)): `0xc597` (`TURING_A` 3D), `0xc5c0` (`TURING_COMPUTE_A`), `0xc5b5` (`TURING_DMA_COPY_A` CE)
> - Memory: `0x3e` System (`NV01_MEMORY_SYSTEM`), `0x40` Video VRAM (`NV01_MEMORY_LOCAL_USER`), `0x70` Virtual (`NV01_MEMORY_VIRTUAL`)

---

## 3. Memory Mapping (`mmap`) & Events: Linux -> macOS IOKit

### 3.1 How `mmap` Works on Linux vs `clientMemoryForType` on macOS

On Linux, `RM_MAP_MEMORY` (`0x4e`) **does not map directly into the calling process's address space**; instead userspace must open an extra fd (`/dev/nvidiaN` or `/dev/nvidiactl`), pass that `fd` as `pDescriptor` inside `NVOS33_PARAMETERS`, and then call `mmap(NULL, len, prot, MAP_SHARED, fd, 0)` (`vm_pgoff == 0`):
- **Arming** ([`node.rs:1339-1476`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L1339-L1476)): Kernel attaches a **single-slot `nv_rs_file_map_insert_*` context** onto that target `file->private_data`:
  1. **System Memory (`Backing::System`)**: Linux inserts physical pages via `vm_insert_page` / `dma_mmap_coherent`, enforcing read-only (`prot = 1`) for RUSD buffers (`0xde`).
  2. **VRAM (`Backing::Video`)**: Linux maps BAR1 aperture via `remap_pfn_range(..., pgprot_writecombine)` (contiguous) or `nv_rs_io_scatter` (discontiguous BAR1 extents).
  3. **Register Windows (`Backing::Register`)**: Maps `0xc461` Turing doorbell (either BAR1 doorbell offset or BAR0 write-only), `0x90e6` master info, or `0x3f` 64 KiB compat window uncached (`caching = 6`, `remap_pfn_range`).
  4. **Channel USERD (`Kind::Channel`)**: Maps the channel's 4 KiB USERD doorbell/GPFIFO pointer block (`client_last` / BAR1).

**macOS `IOUserClient` Equivalent (`clientMemoryForType`)**:
macOS does not pass open file descriptors across ioctls. Instead, `NVDUserClient` eliminates dummy-fd proliferation using a **map-cookie table + `IOUserClient::clientMemoryForType(UInt32 type, IOOptionBits *options, IOMemoryDescriptor **memory)`**:
1. External method `kNvdSelRmMapMemory` calls `ControlNode` `0x4e` and creates an entry in `NVDUserClient`'s per-client pending-map slot table (`type = cookie`, `1..N`), returning `{ mapCookie: u32, addressCookie: u64, size, cacheMode }` (where `addressCookie` acts as the handle key for later `kNvdSelRmUnmapMemory`).
2. Userspace immediately calls `IOConnectMapMemory64(connect, mapCookie, mach_task_self(), &va, &size, kIOMapAnywhere)` (or wraps `NVDUserClient::clientMemoryForType`).
3. Inside `clientMemoryForType(type, *options, *memory)`:
   - Look up `cookie = type`, retain & return the matching `IOMemoryDescriptor*`:
     - **System BO / RUSD**: `IOBufferMemoryDescriptor` (or `IOSubMemoryDescriptor` for sub-range); set `*options |= kIOMapReadOnly` if RUSD/read-only, `*options |= kIOMapDefaultCache` (or write-combine).
     - **BAR1 VRAM**: `IOSubMemoryDescriptor::withSubRange(fBar1MemDesc, bar1Offset, len, kIODirectionInOut)` (for contiguous VRAM; for scattered extents, `IOMultiMemoryDescriptor::withDescriptors`) with `*options |= kIOMapWriteCombineCache`.
     - **BAR0 Register (`0xc461` Doorbell / `0x90e6` / USERD)**: `IOSubMemoryDescriptor::withSubRange(fBar0MemDesc, bar0Off, len, kIODirectionOut /* or InOut */)` with `*options |= kIOMapInhibitCache` (and `kIOMapReadOnly` or write-only page flags where required).
   - **Revocation / GPU teardown**: Call `IOMemoryMap::unmap()` on active client `IOMemoryMap` tracking handles when `UNMAP_MEMORY` or GPU sleep/remove runs.

### 3.2 How Events/Notifiers Work on Linux vs macOS Mach Ports

On Linux ([`events.rs`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/events.rs), [`node.rs:4122-4161`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/node.rs#L4122-L4161), [`rmapi_node.c:8431-8443`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/kernel-open/nvidia/rmapi_node.c#L8431-L8443)):
1. Userspace opens an extra `/dev/nvidiactl` or `/dev/nvidia0` fd (`event_fd`).
2. Calls `NV_ESC_ALLOC_OS_EVENT` (`0xce`) with `{ hClient, hDevice, fd: event_fd }`, registering `event_fd` in `EventTable`.
3. Calls `NV_ESC_RM_ALLOC` (`0x2b`) for class `0x79` (`NV01_EVENT_OS_EVENT`, or `0x05` / `0x78` / `0x7e`) with `hParent` = subdevice/channel/notifier, `data = event_fd`.
4. Userspace calls `poll(event_fd, POLLPRI | POLLIN)`; when non-stall IRQ / `EVENT_POST_EVENT` fires in kernel, Linux sets `context->events` bit 0 and wakes `wait_queue`. Userspace calls `NV_ESC_RM_GET_EVENT_DATA` (`0x52`) to pop queued events (`moreEvents` flag).

**macOS `IOUserClient` Equivalent (Mach Notification Port + Ring)**:
1. Userspace allocates a Mach port (`IONotificationPortCreate` / `mach_port_allocate`) and registers it via `IOConnectSetNotificationPort(connect, kNvdNotifyTypeEvent, port, refCon)` -> overrides **`NVDUserClient::registerNotificationPort(mach_port_t port, UInt32 type, io_user_reference_t refCon)`**.
2. `kNvdSelAllocOsEvent` returns an integer `osEventId` (replacing `event_fd`), stored in `ControlNode`'s `EventTable` (`os_event` key). Userspace passes that `osEventId` inside class `0x79` alloc params.
3. When `EVENT_POST_EVENT` or a non-stall engine interrupt triggers matching event handles, kernel pushes the event record into an `IOSharedDataQueue` (or per-client ring) and signals the registered Mach port (`IODataQueue::sendDataAvailableNotification()` or `mach_msg_send_from_kernel` via `IOUserClient::sendAsyncResult64`). Userspace drains via `IODataQueueDequeue` (zero syscall overhead!) or `kNvdSelRmGetEventData`.

---

## 4. Proposed `NVDUserClient` (`IOUserClient`) External Method Selector Table

Unlike Linux's 3-level user-pointer chasing (`NvP64 params` inside `top`, nested `NvP64` inside `params`), XNU `IOConnectCallMethod` natively carries **scalar inputs/outputs (`uint64_t[16]`) + struct input/output (`<= 4 KiB` inline, or descriptor/OOL via `IOConnectCallAsyncMethod` / `IOMemoryDescriptor`)**.

*Design proposal* (clean, copy-safe wrapper preserving exact `core/` wire payloads):

| Selector | Name | Scalar Inputs (`inputCount`) | Struct Input (`structureInput`) | Output (`scalarOut` / `structureOutput`) | Notes / Mapping to `core/` (`ControlNode`) |
|---|---|---|---|---|---|
| `0` | `kNvdSelOpenClient` / `CardInfo` | `0` | — | `CardInfo[N]` (`72 * N` B) | Replaces `0xc8` `NV_ESC_CARD_INFO` + `0xda` `WAIT_OPEN_COMPLETE`. Also triggers/waits for GSP-RM ready if lazy-booted. |
| `1` | `kNvdSelNegotiateVersion` | `0` | `RmApiVersion` (72 B) | `RmApiVersion` (72 B) | Maps to `0xd2` `ESC_CHECK_VERSION_STR` (`580.178.04` / `620.x`). |
| `2` | `kNvdSelRmAlloc` | `1`: `[nestedRightsLen?]` or `0` | `NVOS64` (48 B) + concatenated `pAllocParms` bytes | `NVOS64` (48 B) + mutated `pAllocParms` | Maps to `0x2b` (`NV_ESC_RM_ALLOC`, also covers `0x28` object alloc). Avoids user-pointer TOCTOU by packing `top(48) \|\| params` in one struct buffer (or `IOMemoryDescriptor::withAddressRange` + `copyBytes` when `> 4 KiB`). |
| `3` | `kNvdSelRmFree` | `0` | `RmFree` (16 B) | `RmFree` (16 B, `status`) | Maps to `0x29` `NV_ESC_RM_FREE`. |
| `4` | `kNvdSelRmControl` | `2`: `[paramsSize, nestedInOutHint]` or `0` | `RmControl` (32 B) + `params` bytes (+ optional nested tail for small buffers; `withAddressRange` if OOL) | `RmControl` (32 B) + mutated `params` (+ `nested` if inlined) | Maps to `0x2a` `NV_ESC_RM_CONTROL`. For large/variable nested lists (`ControlNode::nested_plan`, e.g. `0x2080_0101`), kernel copies user `params` and user `nested` pointers safely using `IOMemoryDescriptor::withAddressRange(..., current_task())` + `prepare()` + `readBytes`/`writeBytes`! |
| `5` | `kNvdSelRmMapMemory` | `0` | `NVOS33_PARAMETERS` (56 B) | `[mapCookie: u64, outAddressKey: u64, actualLen: u64, outFlags: u64]` (`4` scalars) + `NVOS33` | Maps to `0x4e`. Arms `mapCookie` for immediate `IOConnectMapMemory64(connect, mapCookie, ...)`. |
| `6` | `kNvdSelRmUnmapMemory` | `0` | `NVOS34_PARAMETERS` (32 B) | `NVOS34_PARAMETERS` (32 B) | Maps to `0x4f`. Drops `mapCookie` / revokes `IOMemoryMap` + calls `ControlNode::unmap_memory`. |
| `7` | `kNvdSelRmMapMemoryDma` | `0` | `NVOS46_PARAMETERS` (64 B) | `NVOS46_PARAMETERS` (64 B, `dmaOffset` + `status`) | Maps to `0x57` (`NV_ESC_RM_MAP_MEMORY_DMA`). Programs GPU MMU V2 page tables. |
| `8` | `kNvdSelRmUnmapMemoryDma` | `0` | `NVOS47_PARAMETERS` (48 B) | `NVOS47_PARAMETERS` (48 B) | Maps to `0x58` (`NV_ESC_RM_UNMAP_MEMORY_DMA`). |
| `9` | `kNvdSelRmDupObject` | `0` | `NVOS55_PARAMETERS` (28 B) | `NVOS55_PARAMETERS` (28 B) | Maps to `0x34` `NV_ESC_RM_DUP_OBJECT`. |
| `10` | `kNvdSelRmShareObject` | `0` | `NVOS57_PARAMETERS` (24 B) | `NVOS57_PARAMETERS` (24 B) | Maps to `0x35` `NV_ESC_RM_SHARE`. |
| `11` | `kNvdSelAllocOsEvent` | `0` | `AllocOsEvent` (16 B) | `AllocOsEvent` (16 B, `fd` slot holds `osEventId`) | Maps to `0xce` `NV_ESC_ALLOC_OS_EVENT`. Tied to `registerNotificationPort`. |
| `12` | `kNvdSelFreeOsEvent` | `0` | `FreeOsEvent` (16 B) | `FreeOsEvent` (16 B) | Maps to `0xcf` `NV_ESC_FREE_OS_EVENT`. |
| `13` | `kNvdSelRmGetEventData` | `0` | `NVOS41_PARAMETERS` (16 B) | `NVOS41` + event payload (or use `IODataQueue` memory type `0x8000_0001`) | Maps to `0x52` `NV_ESC_RM_GET_EVENT_DATA`. |
| `14` | `kNvdSelStageFirmware` *(privileged)* | `1`: `[totalSize]` | OOL `mach_vm_address_t` / descriptor chunk | `[status]` | **macOS-only M1 helper** (privileged `root` / `entitlement` check): uploads `gsp_tu10x.bin` safely after boot if not using `OSKextRequestResource`. |

> **Guess / Design Note**: For `kNvdSelRmControl` (`0x2a`), macOS `IOConnectCallMethod` inline structs are limited to `4096` bytes (`kIOUserClientMaxStructSize` / `OSAsyncReference64` constraints; several RM controls such as `0x2080_a612` `PMGR_PWR_MONITOR_GET_INFO` 11,680 B and `0x2080_a613` 16,916 B exceed 4 KiB). Therefore, **always support `IOMemoryDescriptor::withAddressRange(userPtr, len, kIODirectionInOut, fOwningTask)`** for `params` / `nested` pointers (the exact IOKit analog of Linux `copy_from_user`/`copy_to_user`) when `structureInput` only carries the fixed 32 B / 48 B `NVOS*` header! This matches `ControlNode::prepare` + `nested_plan` 1-to-1 with zero size caps up to `MAX_PARAMS`.
