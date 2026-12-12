# nv-core HAL to XNU/IOKit Mapping (Target: TU106 / RTX 2060 GSP-RM)

This document maps the clean-room platform abstraction (`HAL` traits and OS shims) between upstream `nv-core` ([core/](file:///Volumes/Data/Projects/nvdriver-macos/core/)), the Linux reference (`reference/nvdriver`), the Windows WDDM reference (`reference/nvdriver-windows`), and the target macOS (Tahoe 26, `x86_64`, XNU/IOKit) kernel driver (`kernel/kext/NVDCore` + `kernel/nv-xnu`).

First bring-up target: **GeForce RTX 2060 (TU106, PCI `10de:1f08`, `ArchFamily::Turing` `0x16`, `boot42_impl = 0x06`, GSP-RM default)** ([chip_arch.rs:17-60](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/gpu/chip_arch.rs#L17-L60), [hardware.rs](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/hardware.rs), [nv-xnu/src/lib.rs:105-108](file:///Volumes/Data/Projects/nvdriver-macos/kernel/nv-xnu/src/lib.rs#L105-L108)).

---

## 1. Ordered Bring-Up Path on Turing (TU106) -> "GSP-RM Booted & RM API Usable"

Linux uses a two-layer split-RM runtime by default (`ga10x_gsp=1`, `runtime_engines=1`, `bringup=0`): the GSP-RM boot/RPC engine (`ga10x*.rs`) and the RM UAPI/routing layer (`gsp_route.rs` + `rmapi_node.rs` driving `nv_core::rmapi::node::ControlNode`). An alternate standalone GSP-RM boot path exists behind `ga10x_gsp=0` ([gsp_bringup.rs:4202-4450](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/gsp_bringup.rs#L4202-L4450)) that supports `gsp_abi=620` framing, but does not run the full kernel-side RM (`ga10x::boot_rm`).

### 1.1 Bring-up Levels (`bringup=0..9` and `runtime_engines`)

Resolved in [`resolve_bringup_mode`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/adapter_start.rs#L2963-L2972) (`runtime_engines=1, bringup=0` -> `level = 9`; any nonzero `bringup=N` overrides `runtime_engines` and disables persistent runtime):

| Level | Path Behavior on Turing GSP-RM (`nv_rs_gpu_first_open`) | Contrast with Pre-GSP Volta (`GV100`) / Maxwell-Pascal |
|---|---|---|
| `bringup=0, runtime_engines=0` | Software-only gate at [`boot_gsp_rm`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/gsp_bringup.rs#L4195-L4197): logs `NOTE_GSP_FAMILY` / `NOTE_GSP_STAGE=1`, zero GPU register writes, returns `-EOPNOTSUPP` (`-95`). | Same on `GV100` (`0` = zero writes); Maxwell/Pascal enables PCI bus mastering before stopping ([GPU_BRINGUP_GUIDE.md:116-137](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/docs/GPU_BRINGUP_GUIDE.md#L116-L137)). |
| `bringup=1..8` | If `ga10x_gsp=1`: [`ga10x::open`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/ga10x.rs#L2086-L2120) boots GSP-RM and `boot_rm()`, publishes facts, and returns immediately without parking (level `< 9`). If `ga10x_gsp=0`: [`boot_gsp_rm`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/gsp_bringup.rs#L4435) tears down the temporary GSP session immediately rather than keeping `GspSessionPool` live. | On `GV100`, levels `1..8` incrementally step `MC` -> `PTIMER` -> `BAR2` -> `NVDEC` -> `PFIFO` -> `PGRAPH` -> `OBJACR` and unload. |
| `bringup=9` or `runtime_engines=1` | Full GSP-RM boot, `boot_rm()`, `publish_facts()`, RUSD linking, non-stall IRQ setup, and persistent runtime session ([ga10x.rs:2086-2118](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/ga10x.rs#L2086-L2118)). | Full LS falcons + persistent `activate_legacy_runtime`. |

---

### 1.2 Step-by-Step Bring-Up Sequence (PCI Probe -> RM API Usable)

| Step | Linux Platform Call (`nvdriver`) | Core Entry Points (`core/nv-core`) | What Happens / Hardware Effect |
|---|---|---|---|
| **0. Module Init** | `rmapi_node.c` init -> [`nv_rs_profile_select`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/rmapi_node.rs#L5136), [`nv_rs_rmapi_set_gsp_abi`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/rmapi_node.rs#L5228), [`nv_rs_rmapi_set_driver_version`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/rmapi_node.rs#L5192) | `rmapi::abi`, `rmapi::client`, `rmapi::node::ControlNode::new` | Allocates global `ControlNode`, sets profile (`580` default for TU106 / `ga10x_gsp=1`), registers `/dev/nvidiactl`. |
| **1. PCI Probe** | [`pci_driver.c`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/kernel-open/nvidia/pci_driver.c) -> `nv_rs_pci_probe` (`pci_adapter.c`) | [`BootId::decode`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/gpu/chip_arch.rs#L65), [`hardware::pci_admitted`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/hardware.rs) | Enables memory BARs (`pci_enable_device_mem` — **defers `pci_set_master`**), maps BAR0 (16 MiB), reads `PMC_BOOT_0` (`0x0`) & `PMC_BOOT_42` (`0xa00`), admits device, checks primary display VGA status, publishes `/dev/nvidiaN` + `GpuTable::add` ([system.rs:81](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/system.rs#L81)). |
| **2. First Open / Gate** | `gpu_owner.c` -> [`nv_rs_gpu_first_open`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/adapter_start.rs#L2987-L3020) -> [`boot_gsp_rm`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/gsp_bringup.rs#L4180) | `BootId::from_pmc_boot`, `ArchFamily::uses_gsp_rm()` | Acquires `GpuLease`, powers on device, verifies Turing+ GSP-RM arch, resolves `level` (`9`), calls `ga10x::open(pci, level)` ([ga10x.rs:2086](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/ga10x.rs#L2086)). |
| **3. Allocate Workspace & Request FW** | [`ga10x::boot`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/ga10x.rs#L1880-L1980) -> [`ga10x_gsp::boot`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/ga10x_gsp.rs#L5048) -> `Ga10xGsp::init` ([ga10x_gsp.rs:2882](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/ga10x_gsp.rs#L2882)) | `gsp_image::GspImage::parse`, `rom_fw` (`VBIOS`), `mmu::vram::read_vram_bytes_for_family` | Heap-allocates `Ga10xGpu` + `Ga10xGsp` + 256 KiB scratch (respecting 1024 B stack limit). Reads VBIOS from BAR0 `PROM` (`0x30_0000`) & probes VRAM size (`fb_size`). Requests external `nvidia/580.178.04/gsp_tu10x.bin` (~30.5 MiB) via `request_firmware`. |
| **4. Prepare Sysmem Payload & Page Tables** | `Ga10xGsp::boot` ([ga10x_gsp.rs:3358-3444](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/ga10x_gsp.rs#L3358-L3444)) -> `bootloader_load`, `gsprm_load`, `libos_init`, `system_info` | `gsp_ucode::bootloader_for`, `gsp_boot::GspRadix3Layout`, `GspSystemInfo`, `GspFwWprMeta` | Loads `gsp_rm_boot_tu10x.bin` (4 KiB) to DMA buffer; copies `gsp_tu10x.bin` `.fwimage` into 2 MiB DMA runs & fills 69,632 B Radix3 page tables; copies `.fwsignature_tu10x`; allocates LibOS arg + log rings + `cmdq`/`msgq` rings (32+32 pages + 1 header page = 260 KiB); builds `GSP_SET_SYSTEM_INFO` & `SET_REGISTRY` RPCs; computes `place_wpr2` FB layout & writes 256 B `GspFwWprMeta`. |
| **5. FWSEC-FRTS & Sysmem Flush (Turing)** | `Ga10xGsp::fwsec_frts` ([ga10x_gsp.rs:2812-2878](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/ga10x_gsp.rs#L2812-L2878)) -> `fwsec2_build`, `setup_sysmem_flush` ([3145-3182](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/ga10x_gsp.rs#L3145-L3182)) | `gsp_ucode::FALCON_BL_TU102`, `fwsec` V2 parser | Verifies WPR2 is not already up (`0x1f_a828 >> 4 == 0`). Builds `FWSEC_CMD_FRTS` + `FALCON_BL_TU102` (768 B). Allocates 256 B-aligned sysmem flush page **<= 40-bit DMA**, **now enables `pci_set_master` (`BootBusMaster::enable`)**, programs `0x10_0c10 = addr >> 8`, runs FWSEC on GSP Falcon, verifies WPR2 up (`0x1f_a824`/`0x1f_a828`). |
| **6. Reset GSP RISC-V & Run SEC2 Booter** | `Ga10xGsp::boot` ([ga10x_gsp.rs:3573-3604](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/ga10x_gsp.rs#L3573-L3604)) | `gsp_ucode::BOOTER_LOAD_TU102`, `gsp_boot::reset_gsp_falcon` / RISC-V bootstrap | Resets GSP into RISC-V, writes `libos.addr()` to GSP `MAILBOX0/1` (`0x040`/`0x044`). Runs signed `booter_load_tu102.bin` on SEC2 Falcon with `wpr_meta_dma`; SEC2 copies/authenticates GSP bootloader + ELF into WPR2 and starts GSP RISC-V. Checks `MAILBOX0` / active state. |
| **7. CPU Sequencer & `GSP_INIT_DONE`** | `Ga10xGsp::wait` ([ga10x_gsp.rs:3611-3639](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/ga10x_gsp.rs#L3611-L3639)) -> `rpc_event` / `run_sequencer` | `gsp_sequencer` (`SequencerHost`), `gsp_rpc` (`EVENT_RUN_CPU_SEQUENCER` `0x1002`, `EVENT_GSP_INIT_DONE` `0x1001`) | Polls `msgq` while servicing LibOS log events, errors, and CPU sequencer bytecodes (`REG_WRITE`, `REG_POLL`, `REG_DELAY_US`, `CORE_START`, `CORE_WAIT_FOR_HALT`, `CORE_RESET`). Waits for `GSP_INIT_DONE` (`result == 0`). |
| **8. Kernel-Side RM Setup (`boot_rm`)** | `Ga10xGpu::boot_rm` ([ga10x.rs:1272-1386](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/ga10x.rs#L1272-L1386)) | `gsp_split_turing`, `rmapi::gpu` | `GET_GSP_STATIC_INFO` RPC -> initializes `ga10x_mem` FB heap split (`client_last`, `int_floor..int_top`) + BAR1 identity PTEs (Turing!), initializes `ga10x_sys` page allocator, queries GR0 context/global buffer sizes (`0x2080_0a32`) & allocates them, queries FIFO device info table (`0x2080_1112`), allocates 64 KiB Display InstMem (`0x2080_0a49`), queries CE class DB (`0x2080_2a06`), enables non-stall IRQs (`ga10x_events::setup`). |
| **9. RM API Publish & Live Runtime** | [`ga10x::publish_facts`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/ga10x.rs#L2061-L2071), `rmapi_node_gpu_add_desc`, `ga10x_rusd_link` | `ControlNode`, `rmapi::gpu::GpuFacts`, `rmapi::rusd` | Publishes VRAM heap bounds + GPU UUID into `ControlNode::gpus`, attaches shared RUSD memory (`0x2080_018a`), parks runtime thread until suspend/unload (`teardown` runs `UNLOADING_GUEST_DRIVER` + `booter_unload_tu102.bin` on SEC2). |

---

## 2. HAL Trait & Platform Callback Matrix (`core/` -> Linux -> Windows -> XNU)

`core/` defines clean `no_std` traits; Linux binds both `core/` traits and `ga10x` C FFI shims (`kernel-open/nvidia/*_adapter.c`). Note: several `pub trait`s in `core/nv-core/src/{fifo,mmu,uvm,vgpu_mediator}` are for **pre-GSP (Maxwell/Pascal/Volta)** execution or **UVM**, which TU106 GSP-RM delegates to GSP firmware (`fifo`, `acr_*`, `bus_stage`, `base_*`) or defers to a later milestone (`uvm`). The table below covers every OS primitive required on the **TU106 GSP-RM + RMAPI path**.

### 2.1 Register I/O & PCI Config

- **Core Traits**:
  - `RegisterIo` ([registers.rs:4-16](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/gpu/registers.rs#L4-L16)): `read32(offset) -> Result<u32, RegError>`, `write32(offset, value)`, `flush()`, `publish_cmdq()`, `refresh_msgq()`. Used by `timer::Io`, `SequencerHost`, `gsp_boot`, `rom_fw`, `pcie_bif`.
  - `SequencerHost: RegisterIo` ([gsp_sequencer.rs:90-108](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/gpu/gsp_sequencer.rs#L90-L108)): `delay_us`, `store_reg`, `core_op(CoreOp::{Reset, Start, WaitForHalt})` (on SEC2/GSP/PMU).
  - `ConfigWindow<B>` ([registers.rs:58-77](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/gpu/registers.rs#L58-L77)): BAR0 + BAR1 `RegisterIo` slice.
- **Linux Implementation**: [`pci_adapter.c:56-250`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/kernel-open/nvidia/pci_adapter.c#L56-L250) (`pci_iomap` BAR0, `readl`/`writel`, `io_rmb`/`wmb`, `nv_rs_pci_bus_master_set`, `pcie_capability_read_dword`, `pci_flr`), [`pci.rs`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/pci.rs).
- **Windows WDDM**: [`pci.rs:19-80`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver-windows/kernel-wddm/src/pci.rs#L19-L80) maps BARs with `MmMapIoSpaceEx(..., PAGE_READWRITE | PAGE_NOCACHE)` and implements `RegisterIo` via volatile 32-bit reads/writes + `fence(SeqCst)`.
- **XNU / IOKit API (`NVDCore.kext` <-> `nv-xnu`)**:
  - BAR mapping: `fPciDevice->mapDeviceMemoryWithRegister(kIOPCIConfigBaseAddress0)` (and `...BaseAddress1`, `...BaseAddress2`) -> `IOMemoryMap*`, `getVirtualAddress()` + `getPhysicalSegment()` for `CardInfo` (`reg_address`/`reg_size`, `fb_address`/`fb_size`).
  - MMIO reads/writes: C inline / Rust `core::ptr::read_volatile` / `write_volatile` on `IOMemoryMap::getVirtualAddress()`, checking `0xffff_ffff` all-ones on disconnect. `wmb()` / `rmb()` / `publish_cmdq()` map to `OSSynchronizeIO()` or compiler/x86 `sfence`/`lfence` (`core::sync::atomic::fence(Ordering::SeqCst)`).
  - PCI config: `fPciDevice->configRead{8,16,32}`, `configWrite{8,16,32}` (already partially used in [NVDCore.cpp:57-63](file:///Volumes/Data/Projects/nvdriver-macos/kernel/kext/NVDCore/NVDCore.cpp#L57-L63)).
  - Memory enable / Bus Master / MSI enable: `fPciDevice->setMemoryEnable(true)` on probe; **defer** `fPciDevice->setBusMasterEnable(true)` until `fwsec_frts` (`setup_sysmem_flush`) matches Linux! Root bridge / upstream port ASPM (`L0s`/`L1`) queried via `IORegistryEntry` parent `IOPCIDevice` (`findPCICapability(kIOPCIPCIExpressCapability)`).

### 2.2 DMA Memory, System Pages & Radix3 / Page Tables

- **Core Traits**:
  - `dma::Backend` ([dma.rs:30-100](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/dma.rs#L30-L100)): `allocate_coherent(bytes, alignment) -> DmaAllocation`, `free_coherent`, `sync_for_device`, `sync_for_cpu`.
  - `dma::CpuAccessBackend: Backend` ([dma.rs:423-436](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/dma.rs#L423-L436)): `write_coherent`, `read_coherent`.
  - `dma::SystemMemoryBackend: CpuAccessBackend` ([dma.rs:439-449](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/dma.rs#L439-L449)): `read_coherent_u32`, `write_coherent_u32`, `zero_coherent`, `fill_coherent`.
  - `mmu::PageTableReader` ([mmu.rs:334](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/mmu.rs#L334)), `LeafWriter` ([mmu.rs:532](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/mmu.rs#L532)), `mmu::transaction::{DmaAllocator, Publication}` ([transaction.rs:10,201](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/mmu/transaction.rs#L10)), `rmapi::vaspace::PageDirectory` ([vaspace.rs:361](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/vaspace.rs#L361)), `rmapi::alloc_registry::SysmemPageAttrs` ([alloc_registry.rs:2764](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/alloc_registry.rs#L2764)).
- **Linux Implementation**:
  - Coherent boot buffers: [`dma_adapter.c:118-320`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/kernel-open/nvidia/dma_adapter.c#L118-L320) (`dma_alloc_coherent` + `dma_set_mask_and_coherent`, **64 MiB cap; max single alloc 2 MiB** for `.fwimage` segments), wrapped by [`dma.rs`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/dma.rs).
  - Non-contiguous scatter sysmem (`ga10x_sys`, user sysmem objects): [`gsp_dma_adapter.c`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/kernel-open/nvidia/gsp_dma_adapter.c) / [`system_memory.rs`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/system_memory.rs) (`alloc_page` + `dma_map_page`, supporting 4 KiB page lists for `GspRadix3Layout` and RM user memory).
- **Windows WDDM**: [`dma.rs:51-118`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver-windows/kernel-wddm/src/dma.rs#L51-L118) uses `MmAllocateContiguousMemorySpecifyCache(..., MmCached)` and avoids compiler `memset` by volatile u64 zeroing.
- **XNU / IOKit API**:
  - **Coherent/Contiguous DMA buffers** (small regions: 4 KiB bootloader, `WPR_META`, `cmdq`/`msgq` 260 KiB, 69,632 B Radix3 PT, `sysmem_flush` 256 B <= 40-bit):
    - `IOBufferMemoryDescriptor::inTaskWithPhysicalMask(kernel_task, kIOMemoryPhysicallyContiguous | kIODirectionInOut | kIOMemoryMapperNone /* or Prepare + IODMACommand */, bytes, physMask)`!
    - **Crucial AppleVTD/IOMMU rule**: `inTaskWithPhysicalMask` returns host physical address only if IOMMU is off; when VT-d / `AppleVTD` is active, **every DMA buffer must be bound through an `IODMACommand`** (`withSpecification(kIODMACommandOutputHost64, 40 /* or 47/64 bits */, 0, kMapped, ...)`, `setMemoryDescriptor(buf)`, `gen64IOVMSegments`) to obtain the **IOVA (`DMA` address)** programmed into the GPU! Do **not** pass `getPhysicalSegment()` straight to the GPU when `AppleVTD` is active.
    - For `sysmem_flush` (TU106 40-bit limit, [`ga10x_gsp.rs:3150`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/ga10x_gsp.rs#L3150)): set `IODMACommand` `numAddressBits = 40` and `physMask = 0x0000_00FF_FFFF_FF00ULL`.
    - Cache attributes: For coherent `cmdq`/`msgq`/sysmem rings on x86_64 macOS, PCIe is hardware cache-coherent (`IODirectionInOut`, `kIOMapDefaultCache` works; or `kIOMapInhibitCache` / `kIOMapWriteCombineCache` for write-only rings), and `OSSynchronizeIO()` / `sfence` flushes store buffers before MMIO doorbells.
  - **Non-contiguous sysmem (`.fwimage` 30.5 MiB & user allocations)**:
    - Allocate individual 4 KiB pages (or <= 2 MiB chunks) via `IOBufferMemoryDescriptor::inTaskWithOptions(kernel_task, kIODirectionInOut | kIOMemoryPageable /* wired on prepare */, bytes, PAGE_SIZE)` (without `kIOMemoryPhysicallyContiguous`), call `prepare(kIODirectionInOut)`, and walk `IODMACommand::gen64IOVMSegments` to populate `GspRadix3Layout` level-2 PTEs (`4096`-byte aligned IOVAs) and RM `system_memory` PTE tables. This avoids XNU contiguous-memory fragmentation failures.

### 2.3 Interrupts (MSI / MSI-X / Non-Stall Engine & GSP Doorbells)

- **Core / Linux**:
  - Linux [`irq_adapter.c`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/kernel-open/nvidia/irq_adapter.c) + [`irq.rs`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/irq.rs) allocates MSI/INTx (`pci_alloc_irq_vectors(PCI_IRQ_MSI | PCI_IRQ_LEGACY)`), separates hard-IRQ top half (`nv_rs_irq_top_half` acking/clearing stall & non-stall intr registers) from threaded work / RM event wakeups (`ga10x_events.rs`). Note: during initial GSP boot (`ga10x_gsp.rs`), `wait()` polls `msgq` with sleeps; non-stall interrupts (`ga10x_events::setup`) wake RM event waiters & semaphores afterwards (`ga10x.rs:1382`).
- **Windows WDDM**: Interrupts handled via `DXGKRNL` `DxgkDdiInterruptRoutine` / `DxgkDdiDpcRoutine`.
- **XNU / IOKit API**:
  - `IOWorkLoop *wl = getWorkLoop();`
  - Prefer `IOFilterInterruptEventSource::filterInterruptEventSource(this, OSMemberFunctionCast(IOInterruptEventSource::Action, ...), OSMemberFunctionCast(IOFilterInterruptEventSource::Filter, ...), fPciDevice, msiIndex)`:
    - Find MSI vector index on `fPciDevice` using `getInterruptType(idx, &intType)` looking for `kIOInterruptTypePCIMessaged` (MSI) or `kIOInterruptTypePCIMessagedX` (MSI-X) before falling back to legacy `kIOInterruptTypeLevel`.
    - **Primary-interrupt safety**: `filter` runs at primary interrupt context (zero locks, zero allocation, MMIO read-only/ack via `IOSimpleLock`), disables/acks GPU top-half interrupt bits and returns `true` to schedule the `IOWorkLoop`-serialized `Action` bottom half (`nv-xnu` event dispatch / `msgq` wakeup).

### 2.4 Timers, Clocks & Busy/Sleep Delays

- **Core Traits**:
  - `timer::Io: RegisterIo` ([timer.rs:4-15](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/gpu/timer.rs#L4-L15)) + `SequencerHost::delay_us` ([gsp_sequencer.rs:94](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/gpu/gsp_sequencer.rs#L94)).
  - GPU `PTIMER` read helpers (`timer.rs`) vs OS wall-clock timeouts (`ga10x_gsp.rs:2102`).
- **Linux Implementation**:
  - [`nano_timer_adapter.c`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/kernel-open/nvidia/nano_timer_adapter.c) + [`nano_timer.rs`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/nano_timer.rs): `ktime_get_ns()`, `ktime_get_raw_ns()`.
  - [`ga10x_adapter.c:214-223`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/kernel-open/nvidia/ga10x_adapter.c#L214-L223): `nv_rs_os_sleep_us` uses `udelay` (`<10 us`), `usleep_range` (`<=20 ms`), `msleep` (`>20 ms`); `nv_rs_os_busy_us` (`udelay`).
- **XNU / IOKit API**:
  - Monotonic nanoseconds: `clock_get_uptime(&absTime); absolutetime_to_nanoseconds(absTime, &ns);` (`<kern/clock.h>`, backed by `mach_absolute_time()`).
  - Busy spin: `IODelay(us)` (`<IOKit/IOLib.h>`, max single call typically <= 1000 us -> loop if longer, or check GPU `PTIMER`).
  - Sleepable wait (process / `IOWorkLoop` / `thread_call` context): `IOSleep(ms)` for `>= 1 ms`, or `clock_delay_until` / `IODelay` for sub-millisecond waits; never `IOSleep` inside an interrupt filter or while holding a spinlock (`IOSimpleLock`).

### 2.5 Locks, Synchronization & Threads / Work Queues

- **Core / Linux**:
  - Linux separates three lock tiers:
    1. Spinlocks (`spin_lock_irqsave` in `irq_adapter.c` / `dma_adapter.c`) for interrupt/shared state.
    2. Sleeping mutexes: `nv_rs_rmapi_lock` ([rmapi_node.c:8531](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/kernel-open/nvidia/rmapi_node.c#L8531)), `nv_rs_rm_api_lock`, `nv_rs_pci` register mutex.
    3. Per-thread tracking / timeout bookkeeping: [`thread_adapter.c:8-21`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/kernel-open/nvidia/thread_adapter.c#L8-L21) (`current->pid`, `in_interrupt()`, CPU id).
  - Work queues / background polling: `ga10x` runtime thread + `nv_rs_gpu_nice_schedule_if_active`.
- **Windows WDDM**: [`sync.rs:14-85`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver-windows/kernel-wddm/src/sync.rs#L14-L85) wraps `KSPIN_LOCK` (`KeInitializeSpinLock` / `KeAcquireSpinLockRaiseToDpc` / `KeAcquireSpinLockAtDpcLevel`).
- **XNU / IOKit API**:
  - Sleeping mutexes: `IOLockAlloc()` / `IOLockLock()` / `IOLockUnlock()` (or `IORecursiveLock` only where recursion is explicitly needed; avoid recursive locks in new code).
  - IRQ-safe spinlocks: `IOSimpleLockAlloc()` / `IOSimpleLockLockDisableInterrupt()` (paired with `IOSimpleLockUnlockEnableInterrupt(state)`) to match Linux `spin_lock_irqsave` for ISR <-> workloop/RM synchronization.
  - Current thread / CPU / interrupt context: `current_thread()` (`thread_tid(current_thread())` for unique 64-bit tid, `proc_selfpid()` for BSD PID in RM access checks), `ml_at_interrupt_context()` (`<machine/machine_routines.h>`), `cpu_number()`.
  - Worker / async callbacks: `thread_call_allocate_with_options(..., THREAD_CALL_PRIORITY_KERNEL)` + `thread_call_enter` / `thread_call_enter_delayed`, or `IOCommandGate::runAction` on `IOWorkLoop` to serialize control operations cleanly without wedging the interrupt workloop.
  - Sleep/wake wait queues (for RPC wait or `WAIT_OPEN_COMPLETE`): `lck_mtx_sleep` / `IOLockSleep(lock, event, THREAD_INTERRUPTIBLE)` + `IOLockWakeup(lock, event, false)` (or `semaphore_timedwait` via KPI if declared).

### 2.6 Firmware Loading & VBIOS

- **Core Traits**:
  - `rom_fw::Backend` ([rom_fw.rs](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/gpu/rom_fw.rs)): reads on-card VBIOS from BAR0 `NV_PROM_DATA` (`0x30_0000`) or ACPI `_ROM`.
  - External GSP ELF parsing: [`gsp_image::GspImage::parse`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/gpu/gsp_image.rs#L640-L694) (`no_std`, zero-copy parser over `&[u8]`).
- **Linux Implementation**:
  - [`rom_fw_adapter.c`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/kernel-open/nvidia/rom_fw_adapter.c) reads BAR0 `PROM` (`0x30_0000`) via `RegisterIo` / ACPI `_ROM`.
  - [`firmware.rs`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/firmware.rs) + [`ga10x_adapter.c:72-163`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/kernel-open/nvidia/ga10x_adapter.c#L72-L163) calls Linux `request_firmware` / `request_firmware_direct` loading ~30.5 MiB `gsp_tu10x.bin` from `/lib/firmware/nvidia/580.178.04/` or `/usr/lib/firmware/nvdriver/580.178.04/` ([GSP_FIRMWARE.md:12-25](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/docs/GSP_FIRMWARE.md#L12-L25)).
- **Windows WDDM**: [`firmware.rs:58`](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver-windows/kernel-wddm/src/firmware.rs#L58) uses `ZwCreateFile` / `ZwReadFile` on `\SystemRoot\System32\drivers\gsp_tu10x.bin`.
- **XNU / IOKit API (30.5 MiB problem!)**:
  - **Option A (`OSKextRequestResource`) — CAUTION**: Apple's `OSKextRequestResource` (`<libkern/OSKextLib.h>`) asynchronously requests a resource from `NVDCore.kext/Contents/Resources/` via `kextd` / user-space helper. **Pitfalls**: (1) If called synchronously inside `IOService::start()` before BSD root VFS / `kextd` is ready during boot, it will **deadlock** (`start()` blocks `kextd` / IOKit matching)! (2) Passing a 30.5 MiB blob through `OSKextRequestResource` uses Mach/OSData IPC allocation — works once root & `kextd` are up (e.g. deferred `thread_call` or triggered on first `NVDUserClient::open` / IOUserClient resource upload), **never inside `start()`**.
  - **Option B (Recommended for M1..M2 & Tahoe 26 reliability — Vnode KPI or UserClient Staging)**:
    1. **Deferred on-demand load via `IOUserClient` / launchd daemon** (no undocumented VFS KPI needed): On probe (`start()`), `NVDCore` only reads PCI config + `PMC_BOOT_0/42` (or defers even BAR0 touch) and publishes `IOService`. Either a privileged `nvdriverd` LaunchDaemon or the first Metal/RM client pushes the SHA-256-verified `.bin` via an `IOMemoryDescriptor` / `IOExternalMethod` (validated in kernel against `GspImage::parse` version & signature section!), OR
    2. `vnode_open` / `vn_rdwr` from `/Library/Application Support/nvdriver/firmware/580.178.04/gsp_tu10x.bin` on a kernel worker thread *after* `IOBSDMount` / first client open. (*Guess/verification note*: Apple restricts some `vnode_*` KPIs under modern macOS KPI sets or deprecated warnings in macOS 26 KDK — verify against the installed Xcode 26.5 `Kernel.framework` headers before choosing Option B2 vs B1 / `OSKextRequestResource`!)

### 2.7 `OsMemory` (RM Userspace / Kernel Memory Trait) & Logging / Allocator

- **Core Trait**: [`OsMemory`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/rmapi/memory.rs#L2031-L2266) — abstracts OS-side backing allocation, DMA pin/page-address extraction, `user_map` / `add_context` (`mmap` arming), `map_video` (BAR1 apertures), `map_register` / `map_doorbell`, `kernel_map_va`, and `map_pascal_userd` ([rmapi_node.rs](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/rmapi_node.rs) implements `KernelOs`).
  - **XNU Mapping**: Backed by `IOBufferMemoryDescriptor` (sysmem `Pages` slot table) + `IOMemoryDescriptor::createSubMemoryDescriptor` for `BAR1`/`BAR0` subranges passed to `IOUserClient::clientMemoryForType` (detailed in [RM-UAPI.md](file:///Volumes/Data/Projects/nvdriver-macos/docs/RM-UAPI.md)).
- **Logging & Heap Allocator**:
  - Core/Linux uses `dev_info` / `dev_err` ([ga10x_adapter.c:178-211](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/kernel-open/nvidia/ga10x_adapter.c#L178-L211)); Windows uses `klog.rs` (`ZwWriteFile` ring buffer).
  - XNU already has M0 `nvd_xnu_alloc_zero` / `nvd_xnu_free` / `nvd_xnu_log` / `nvd_xnu_panic` in [`nvd_rust.h:37-40`](file:///Volumes/Data/Projects/nvdriver-macos/kernel/nv-xnu/include/nvd_rust.h#L37-L40) implemented over `IOMallocZero` / `IOFree` / `IOLog` / `panic`.

---

## 3. Prioritised Minimal Subset for TU106 GSP-RM Boot (M1)

To hit the M1 milestone ("GSP-RM booted + `GET_GSP_STATIC_INFO` succeeded + clean unload", **before** display/Metal submission or `ControlNode` UAPI), implement only in this priority order:

| Priority | Component | Minimal Requirement on XNU | Can Stub / Defer for M1? |
|---|---|---|---|
| **P0** | **Safe PCI + BAR0 MMIO** | `NVDCore` maps BAR0 (`kIOPCIConfigBaseAddress0`), reads `PMC_BOOT_0` (`0x0`) / `PMC_BOOT_42` (`0xa00`), exposes `RegisterIo` + `SequencerHost`. **Keep `setBusMasterEnable(false)` until P2**. | BAR1 mapping (needed at `boot_rm` P3), MSI interrupts (M1 uses `msgq` polling), `-nvdoff` safety kill-switch already present ([NVDCore.cpp:12](file:///Volumes/Data/Projects/nvdriver-macos/kernel/kext/NVDCore/NVDCore.cpp#L12)). |
| **P0** | **Timers + Locks + Log** | `IODelay` / `IOSleep`, `clock_get_uptime` -> ns, `IOLock`, `nvd_xnu_log`. | `thread_call` async workers, `IOSimpleLock` ISR locking, telemetry polling. |
| **P1** | **DMA + IOVA (`IODMACommand`)** | Coherent alloc + `IODMACommand` (40-bit mask for `sysmem_flush` 256 B; 47/64-bit for `WPR_META`, `cmdq`/`msgq`, `libos`, `sig`, `boot`), plus 4 KiB scatter page lists for `.fwimage` Radix3 PTs. | Contiguous >2 MiB buffers (never needed!), BAR1 identity PTs, userspace `OsMemory` pinning. |
| **P1** | **Firmware Ingestion** | Load `nvidia/580.178.04/gsp_tu10x.bin` (~30.5 MiB) outside `start()` (via `OSKextRequestResource` from deferred thread or userspace loader method) + read VBIOS from BAR0 `PROM` (`0x30_0000`). `BOOTER_LOAD_TU102`, `BOOTER_UNLOAD_TU102`, `FALCON_BL_TU102`, and `gsp_rm_boot_tu10x.bin` are **already compiled into `nv-core`** (`gsp_ucode.rs`). | ACPI `_ROM` VBIOS fallback, `_DOD`/`JT`/`NVOP` Optimus DSMs (TU106 RTX 2060 desktop is discrete, not mobile Optimus; zeroed `acpiMethodData` works for initial boot). |
| **P2** | **FWSEC-FRTS + Booter + `GSP_INIT_DONE`** | `Ga10xGsp::boot()` -> check `WPR2` (`0x1f_a828`) clear -> `fwsec2_build` -> `setup_sysmem_flush` (`setBusMasterEnable(true)`) -> `FWSEC` on GSP -> SEC2 `booter_load_tu102.bin` -> `SequencerHost` -> poll `GSP_INIT_DONE` -> unload with `UNLOADING_GUEST_DRIVER` + `booter_unload_tu102.bin`. | `ga10x_gsp=0` standalone path & R620 `ucodes_tu10x.bin` (stick to R580 `580.178.04` unified path first). |
| **P3** | **`boot_rm` + Facts** | `GET_GSP_STATIC_INFO`, BAR1 identity PTEs, `ga10x_sys` page pool, GR0 context/global alloc, `DEVICE_INFO_TABLE`, `ControlNode` + `NVDUserClient`. | `init_telemetry` (`hwmon`), `ga10x_events` non-stall IRQ (only needed once channels/fences run). |

---

## 4. Linux-isms, Hardware Quirks & XNU Pitfalls

1. **Zero `memcpy` / `memset` / SIMD in Kernel Objects (Enforced by Rust Target)**:
   - Upstream `core/` avoids large struct moves (`core/nv-core/src/rmapi/system.rs:52-54`) because kernel objects cannot emit libc `memcpy`/`memset`/`memcmp` or SSE/AVX instructions.
   - `nvdriver-macos` already enforces `-mmx,-sse,-sse2,-sse3,-ssse3,-sse4.1,-sse4.2,-avx,-avx2,+soft-float`, `disable-redzone: true`, and `panic-strategy: abort` in [x86_64-apple-kernel.json](file:///Volumes/Data/Projects/nvdriver-macos/kernel/targets/x86_64-apple-kernel.json). Keep byte loops volatile / explicit (`fw::copy`, `fw::zero`) and check `nm` / `otool -Iv` on `libnv_xnu.a` for stray `_memcpy`/`_memset`.
2. **Kernel Stack Frame Budget (Linux `<= 1,024 B`; XNU 16 KiB Total)**:
   - Linux `check_kernel_module.py` caps fixed function stack frames at 1,024 B ([GPU_BRINGUP_GUIDE.md:70](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/docs/GPU_BRINGUP_GUIDE.md#L70)). XNU kernel thread stacks are 16 KiB (`KERNEL_STACK_SIZE = 4 * PAGE_SIZE`) shared across deep IOKit call stacks. Allocate `Ga10xGpu`, `Ga10xGsp`, `ControlNode`, scratch buffers (`256 KiB` / `64 KiB`), and staging workspaces strictly on the heap via `Box`/`alloc` (`#[inline(never)]` around large state builders), just like Linux ([ga10x.rs:1968](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/ga10x.rs#L1968)) and Windows ([gsp_session.rs](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver-windows/kernel-wddm/src/gsp_session.rs)).
3. **VT-d / `AppleVTD` IOMMU Assumptions**:
   - Do **not** assume DMA address == CPU physical address (`phys_addr` != `IOVA`). Every `IOBufferMemoryDescriptor` handed to GSP, SEC2, or `sysmem_flush` **must** get its bus address from `IODMACommand::gen64IOVMSegments`.
   - Keep `IODMACommand` active (`prepare()`) for the entire lifetime GSP-RM holds the memory; on forced unload without `UNLOADING_GUEST_DRIVER` + `booter_unload_tu102.bin`, **quarantine** the DMA descriptors (leak rather than `complete()`/free) just like Linux's `dma_leaked` slot quarantine ([ga10x.rs:1696-1710](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/ga10x.rs#L1696-L1710)), or AppleVTD will fault/panic the machine.
4. **TU106 40-Bit `sysmem_flush` & Bus Master Ordering**:
   - Turing requires `sysmem_flush` DMA address `< (1ULL << 40)` ([ga10x_gsp.rs:3150](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/ga10x_gsp.rs#L3150)), programmed into `0x10_0c10` (`addr >> 8`).
   - Do **not** call `fPciDevice->setBusMasterEnable(true)` during `start()` if FWSEC/GSP initialization isn't running yet, mirroring `BootBusMaster::enable` ([ga10x_gsp.rs:3160](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/ga10x_gsp.rs#L3160)).
5. **Avoid Contiguous Allocation for the 30.5 MiB `.fwimage`**:
   - On macOS, calling `IOMallocContiguous` or `inTaskWithPhysicalMask(..., kIOMemoryPhysicallyContiguous)` for 30 MiB will frequently fail after uptime. Linux splits `.fwimage` into `<= 2 MiB` chunks feeding the 69,632 B 3-level Radix3 PT ([dma_adapter.c:20-26](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/kernel-open/nvidia/dma_adapter.c#L20-L26)). On XNU, using **4 KiB non-contiguous wired pages** (`IOBufferMemoryDescriptor` + `IODMACommand::gen64IOVMSegments`) matches the hardware Radix3 level-2 4 KiB PTE format natively with 0 contiguous-memory pressure.
6. **Single-GPU Host & EFI / UEFI Display Coexistence**:
   - On this development Hackintosh, the TU106 RTX 2060 is the **sole display adapter** driving the EFI/GOP framebuffer (`BAR1` aperture).
   - **Never** blank BAR1, run `FWSEC-FRTS` (`WPR2`), or reset GSP without first checking `0x1f_a828` (WPR2 state) and accounting for active EFI display scanout, and keep `-nvdoff` in `NVDCore::probe` so OpenCore boot-args can always cleanly abort driver attachment.
   - Note also: Linux checks Resizable BAR (`ReBAR`) / 64-bit BAR1 sizing via PCI caps; macOS EFI / OpenCore handles PCI BAR sizing before kernel boot (`Above4GDecoding` / `ResizeAppleGpuBars`). `NVDCore` reads `IOMemoryDescriptor::getLength()` for BAR1 (256 MiB default on TU106, or resized).
7. **exFAT vs APFS Build Environment (`AGENTS.md` §3)**:
   - `/Volumes/Data` is exFAT (no symlinks, no `root:wheel` permissions). Keep `CARGO_TARGET_DIR` and `.kext` staging bundles on APFS (`NVD_BUILD=$HOME/nvd-build`).

---

## 5. TU106 GSP Firmware Manifest & Sources

### 5.1 Official Source (`nvdriver-firmware`)

All external NVIDIA-signed binary blobs come from official NVIDIA Linux installers re-packaged with manifests, SHA-256 checksums, and licenses at [`github.com/nvdriver/nvdriver-firmware/releases`](https://github.com/nvdriver/nvdriver-firmware/releases) ([GSP_FIRMWARE.md:54-76,190-200](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/docs/GSP_FIRMWARE.md#L54-L76)):

- Archive naming: `nvidia-linux-x86_64-<version>-firmware.tar.zst` (+ `.sha256`), URL `https://github.com/nvdriver/nvdriver-firmware/releases/download/linux-v<version>/`.
- Verified installer helper: `reference/nvdriver/tools/install_gsp_firmware.py`.

### 5.2 Complete Binary Inventory for TU106 (RTX 2060)

| Component | Source / Repo Path | Exact Size | Version / Section Notes |
|---|---|---|---|
| **External GSP-RM ELF64 (Primary R580)** | `nvidia/580.178.04/gsp_tu10x.bin` (or `nvdriver/580.178.04/gsp_tu10x.bin`) | **30,469,792 B** `.fwimage` payload (plus ELF hdrs / sigs -> ~30.5–31 MiB total; Radix3 PTs = **69,632 B** = `1 + 1 + 15` 4 KiB pages) | Verified baseline for TU106 (`ga10x_gsp=1`, Linux PR `#436`). ELF section `.fwversion` = `"580.178.04"`, signature section = **`.fwsignature_tu10x`** ([gsp_image.rs:660-706](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/gpu/gsp_image.rs#L660-L706), [dma_adapter.c:21-22](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/kernel-open/nvidia/dma_adapter.c#L21-L22)). |
| **External GSP-RM ELF64 (Alt R580)** | `nvidia/580.196.07/gsp_tu10x.bin` | ~30.5 MiB `.fwimage` | Supported automatically when `driver_version=580.196.07` ([gsp_image.rs:259](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/gpu/gsp_image.rs#L259)); requires matching 580.196.07 Booters. |
| **External GSP-RM + Ucodes (R620 line)** | `nvidia/620.70.06/gsp_tu10x.bin`, `620.73.04`, `620.85.02` + `ucodes_tu10x.bin` | ~30+ MiB (`gsp_tu10x.bin`) + companion ucodes | Used if targeting R620+ ABI (`gsp_abi=620` / `620.*` driver profile; [`gsp_image.rs:264-277,333-343`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/gpu/gsp_image.rs#L264-L277)). |
| **GSP RISC-V Bootloader (Embedded)** | `core/nv-core/src/gpu/ucode/gsp_rm_boot_tu10x.bin` (`TU10X`) | **4,096 B** | Embedded in `nv-core` ([gsp_ucode.rs:40-46,207-216](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/gpu/gsp_ucode.rs#L40-L46)); version 4 (`code/data/manifest = 0`). |
| **SEC2 HS Booter Load (Embedded)** | `core/nv-core/src/gpu/ucode/booter_load_tu102.bin` (580.178.04) / `580.196.07/booter_load_tu102.bin` | **59,272 B** (`580.178.04`) / **59,784 B** (`580.196.07`) | Embedded MIT bindata ([gsp_ucode.rs:70,87,234,246](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/gpu/gsp_ucode.rs#L70)). TU106 uses **TU102** booters (not TU116). |
| **SEC2 HS Booter Unload (Embedded)** | `core/nv-core/src/gpu/ucode/booter_unload_tu102.bin` (580.178.04) / `580.196.07/booter_unload_tu102.bin` | **39,304 B** (`580.178.04`) / **40,328 B** (`580.196.07`) | Embedded MIT bindata ([gsp_ucode.rs:71,88,234,246](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/gpu/gsp_ucode.rs#L71)); run on clean suspend/unload. |
| **Falcon Generic BL (Embedded)** | `core/nv-core/src/gpu/ucode/falcon_bl_tu102.bin` | **768 B** | Embedded MIT bindata ([gsp_ucode.rs:78,237](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/gpu/gsp_ucode.rs#L78)); loads on-card VBIOS FWSEC on GSP Falcon. |
| **VBIOS FWSEC V2 (On-Card PROM)** | GPU `PROM` (`0x30_0000`) / ACPI `_ROM` | ~64–256 KiB BIT/PCI ROM (`FALCON_UCODE_DESC_V2`) | Extracted dynamically at boot from card VBIOS by `rom_fw` + `fwsec2_build` ([ga10x_gsp.rs:2831-2833](file:///Volumes/Data/Projects/nvdriver-macos/reference/nvdriver/src/nvidia/kernel/ga10x_gsp.rs#L2831-L2833)). |
