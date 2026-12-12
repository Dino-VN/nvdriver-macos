# M5d: Turing TU106 Compute/Copy Command Encoder & `librmapi` Backend for `NVDMetal.bundle`

For the subsequent schedule/token handshake, completion fixes and explicit
compute probe, see [M5E-NATIVE-COMPUTE.md](M5E-NATIVE-COMPUTE.md).

Milestone M5d implements clean-room Turing TU106 (`10de:1f08`, SM 7.5) hardware command
encoding — 256-byte Queue Meta Data (QMD v2.2) descriptors and GPFIFO pushbuffers for
compute (`0xC5C0`), DMA copy/fill (`0xC5B5`), and channel semaphores (`0xC46F`/`0xC56F`) —
and wires a `librmapi`-backed `nvd_backend_ops_t` implementation into `NVDMetal.bundle`.
Both live (`IokitTransport` -> `NVDCore`) and offline (`RMAPI-Mock` -> `librmapi::MockTransport`)
modes share the exact same QMD, CB0, and pushbuffer emission code.

---

## 1. Files Added & Updated

| File | Purpose |
|---|---|
| [`userspace/metal/NVDMetal/src/nvd_turing_qmd.h`](../userspace/metal/NVDMetal/src/nvd_turing_qmd.h), [`nvd_turing_qmd.c`](../userspace/metal/NVDMetal/src/nvd_turing_qmd.c) | 256-byte (64-dword) Turing QMD v2.2 builder & decoder using Mesa MIT `clc3c0qmd.h` / `clc5c0qmd.h` and `drf.h` (`NVVAL_MW_SET`/`GET`), with `_Static_assert` cross-checks between `QMDV02_02` and `QMDV02_03`. |
| [`userspace/metal/NVDMetal/src/nvd_pushbuf.h`](../userspace/metal/NVDMetal/src/nvd_pushbuf.h), [`nvd_pushbuf.c`](../userspace/metal/NVDMetal/src/nvd_pushbuf.c) | Turing GPFIFO method-header encoder/decoder (`INC`, `NON_INC`, `IMMD`, `ONE_INC`), 64-bit `GP_ENTRY` encoder/decoder, and emitters for `NVC5C0` compute dispatch, `NVC5B5` buffer copy & remap fill, and `NVC46F`/`NVC56F` semaphore release. |
| [`userspace/metal/NVDMetal/src/nvd_rmapi_backend.h`](../userspace/metal/NVDMetal/src/nvd_rmapi_backend.h), [`nvd_rmapi_backend.c`](../userspace/metal/NVDMetal/src/nvd_rmapi_backend.c) | `nvd_backend_ops_t` backed by statically linked `librmapi.a` (`nvd_rm_*` C ABI), `nvd_air_compile_compute_sm75`, `nvd_nil_compute_layout`, `nvd_turing_qmd`, and `nvd_pushbuf`. Manages RM object hierarchy, 1 MiB per-queue ring (USERD, GPFIFO, semaphores, pushbuf, QMD, CB0), SASS VRAM upload, and host-inspectable submission records. |
| [`userspace/metal/NVDMetal/src/NVDMTLDevice.m`](../userspace/metal/NVDMetal/src/NVDMTLDevice.m), [`NVDMTLPrivate.h`](../userspace/metal/NVDMetal/src/NVDMTLPrivate.h) | Wires `initWithAcceleratorPort:` (`port != IO_OBJECT_NULL`) to `nvd_rmapi_backend_create_live()` and adds `+[NVDMTLDevice newOfflineRmapiDevice]` for offline `RMAPI-Mock` testing. |
| [`tools/build-metal.sh`](../tools/build-metal.sh) | Builds `librmapi.a` into `$HOME/nvd-build/rmapi`, compiles the Turing QMD/pushbuf/RMAPI sources against Mesa's MIT Nouveau headers, statically links `librmapi.a` into `NVDMetal.bundle`, ad-hoc signs, and builds `nvd-metal-test`. |
| [`userspace/metal/NVDMetal/test/nvd_metal_test.m`](../userspace/metal/NVDMetal/test/nvd_metal_test.m) | Adds step `[9/9]` verifying end-to-end MSL `vec_add` -> SM 75 SASS upload -> `MTLBlitCommandEncoder` copy & fill + `MTLComputeCommandEncoder` dispatch -> raw pushbuffer & pointer-chased 256-byte QMD + CB0 decode under Seatbelt `(deny iokit-open)`. |

---

## 2. Turing TU106 Hardware Method & QMD Layout (Mesa Citations)

All register/method numbers and bit positions are compiled directly from Mesa 26.3.1 MIT
Nouveau class headers (`$HOME/nvd-src/mesa/src/nouveau/headers/`) and cross-checked with
`_Static_assert`s.

### 2.1 Subchannels & Pushbuffer Method Headers
- Subchannels (`src/nouveau/headers/nv_push.h:68-96`, `core/nv-core/src/gpu/gv100_ce_scrub.rs:9`):
  - `0` (`NVD_SUBCH_HOST`): GPFIFO host methods (`< 0x100`: `TURING_CHANNEL_GPFIFO_A` `0xC46F` / `AMPERE_CHANNEL_GPFIFO_A` `0xC56F`, identical offsets in `clc46f.h` and `clc56f.h`).
  - `1` (`NVD_SUBCH_COMPUTE`): `TURING_COMPUTE_A` (`0xC5C0`).
  - `4` (`NVD_SUBCH_COPY`): `TURING_DMA_COPY_A` (`0xC5B5`).
- DMA header format (`clc46f.h:285-336` / `clc56f.h:285-336`):
  `[31:29] SEC_OP` (`1=INC`, `3=NON_INC`, `4=IMMD`, `5=ONE_INC`), `[28:16] COUNT/IMMD13`, `[15:13] SUBCH`, `[11:0] METHOD >> 2`.
- GPFIFO 64-bit entry (`clc46f.h:265-278`, `core/nv-core/src/channels.rs:74-83`):
  `gp0 = pb_va[31:2] << 2`, `gp1 = pb_va[39:32] | (num_dwords << 10) | (sync_wait << 31)`.

### 2.2 Compute Dispatch (`NVC5C0`, `nvidia/classes/clc5c0.h`)
| Method | Offset | Encoding | Citation |
|---|---:|---|---|
| `SET_OBJECT` | `0x0000` | `0xC5C0` (`TURING_COMPUTE_A`) | `clc5c0.h:33` |
| `WAIT_FOR_IDLE` | `0x0110` | `0` (`IMMD`) | `clc5c0.h:51` |
| `INVALIDATE_SHADER_CACHES` | `0x021C` | `INSTRUCTION(1<<0) \| DATA(1<<4) \| CONSTANT(1<<12)` = `0x1011` (`IMMD`) | `clc5c0.h:220-235` |
| `SET_SHADER_SHARED_MEMORY_WINDOW_A/B` | `0x02A0`/`0x02A4` | `0x0000_0000_FE00_0000` | `clc5c0.h:339-343`, `gv100.rs:144` |
| `SET_SHADER_LOCAL_MEMORY_WINDOW_A/B` | `0x07B0`/`0x07B4` | `0x0000_0000_FF00_0000` | `clc5c0.h:500-504`, `gv100.rs:147` |
| `SEND_PCAS_A` | `0x02B4` | `qmd_gpu_va >> 8` (256 B aligned, `< 2^40`) | `clc5c0.h:356-357` |
| `SEND_SIGNALING_PCAS_B` | `0x02BC` | `INVALIDATE_TRUE(1<<0) \| SCHEDULE_TRUE(1<<1)` = `0x3` (`IMMD`) | `clc5c0.h:363-369`, `nvk_cmd_dispatch.c:344-348` |

> **Hardware note (Turing vs Ampere):** Turing `TURING_COMPUTE_A` (`0xC5C0`) uses
> `NVC5C0_SEND_SIGNALING_PCAS_B` (`0x02BC`). `SEND_SIGNALING_PCAS2_B` (`0x02C0`) was
> introduced on Ampere (`NVC6C0`), as verified in `clc5c0.h` and `nvk_cmd_dispatch.c:344-352`.

### 2.3 Turing QMD v2.2 (`clc3c0qmd.h` & `clc5c0qmd.h`, 256 bytes / 64 dwords)
Mesa NAK (`src/nouveau/compiler/nak/qmd.rs:663-695,893`) emits QMD v2.2 (`QMD_MAJOR_VERSION=2`,
`QMD_VERSION=2`) for Volta through Turing (`cls_compute < AMPERE_COMPUTE_A`), and every field
offset in `NVC3C0_QMDV02_02_*` (`clc3c0qmd.h`) is bit-for-bit identical to `NVC5C0_QMDV02_03_*`
(`clc5c0qmd.h`):
- Version & flags: `QMD_MAJOR_VERSION` `MW(583:580)=2`, `QMD_VERSION` `MW(579:576)=2`, `SM_GLOBAL_CACHING_ENABLE` `MW(134:134)=1`, `API_VISIBLE_CALL_LIMIT` `MW(378:378)=NO_CHECK(1)`, cache-invalidate bits `MW(191:186)`.
- Grid/block: `CTA_RASTER_WIDTH` `MW(415:384)`, `HEIGHT` `MW(431:416)`, `DEPTH` `MW(463:448)`; `CTA_THREAD_DIMENSION0/1/2` `MW(607:592)`, `MW(623:608)`, `MW(639:624)`.
- Shader resources: `PROGRAM_ADDRESS_LOWER/UPPER` `MW(1567:1536)` / `MW(1584:1568)` (49-bit VA, 256 B aligned), `REGISTER_COUNT_V` `MW(656:648)` (9-bit), `BARRIER_COUNT` `MW(959:955)` (5-bit), `SHARED_MEMORY_SIZE` `MW(561:544)` (256 B aligned) with Turing TU106 `{32, 64}` KiB SM carveouts (`nouveau_device.c:263-272`, `nak/qmd.rs:551-606`: `(kb/4)+1` -> `9` for 32 KiB, `17` for 64 KiB).
- Constant Buffer 0 (Metal `[[buffer(b)]]` table at byte offset `8*b`): `CONSTANT_BUFFER_VALID(0)` `MW(640:640)=1`, `ADDR_LOWER/UPPER(0)` `MW(1055:1024)` / `MW(1072:1056)`, `INVALIDATE(0)` `MW(1074:1074)=1`, `SIZE_SHIFTED4(0)` `MW(1087:1075)`.
- Completion semaphore: `SEMAPHORE_RELEASE_ENABLE0` `MW(138:138)=1`, `RELEASE_MEMBAR_TYPE` `MW(366:366)=FE_SYSMEMBAR(1)`, `CWD_MEMBAR_TYPE` `MW(369:368)=L1_SYSMEMBAR(1)`, `RELEASE0_ADDRESS_LOWER/UPPER` `MW(767:736)` / `MW(775:768)` (40-bit VA), `RELEASE0_STRUCTURE_SIZE` `MW(799:799)=ONE_WORD(1)`, `RELEASE0_PAYLOAD` `MW(831:800)`.

### 2.4 DMA Copy & Remap Fill (`NVC5B5`, `nvidia/classes/clc5b5.h`)
- Copy (`nvk_cmd_copy.c:386-405`): `OFFSET_IN_UPPER/LOWER` (`0x0400`/`0x0404`), `OFFSET_OUT_UPPER/LOWER` (`0x0408`/`0x040C`), `LINE_LENGTH_IN` (`0x0418`), `LINE_COUNT` (`0x041C = 1`), `LAUNCH_DMA` (`0x0300`, `PIPELINED | FLUSH_ENABLE | SRC_PITCH | DST_PITCH | MULTI_LINE_ENABLE` = `0x385`).
- Fill (`nvk_cmd_copy.c:899-946`, `gv100_ce_scrub.rs:37-47`): `SET_REMAP_CONST_A/B` (`0x0700`/`0x0704`), `SET_REMAP_COMPONENTS` (`0x0708`, 4-byte aligned or 1-byte fallback), `OFFSET_OUT_UPPER/LOWER`, `LINE_LENGTH_IN`, `LINE_COUNT = 1`, `LAUNCH_DMA` (`0x0300`, `PIPELINED | FLUSH_ENABLE | SRC_PITCH | DST_PITCH | REMAP_ENABLE` = `0x585`).

### 2.5 GPFIFO Host Semaphore Release (`NVC46F`/`NVC56F`, `clc46f.h:200-240` / `clc56f.h:205-245`)
- `INC` count `5` starting at `SEM_ADDR_LO` (`0x005C`): `SEM_ADDR_LO` (`va[31:2] << 2`), `SEM_ADDR_HI` (`va[39:32]`), `SEM_PAYLOAD_LO`, `SEM_PAYLOAD_HI`, `SEM_EXECUTE` (`OPERATION_RELEASE(1) | RELEASE_WFI_EN(1<<20) | PAYLOAD_SIZE_64BIT(1<<24)` = `0x01100001`).

---

## 3. Verification Commands & Observed Results

All builds and tests ran on **x86_64 macOS 26.7.3 (Xcode 26.5)** with build output under
`$HOME/nvd-build`, zero compiler or linker warnings, and zero IOKit opens:

1. **Build & ad-hoc sign `NVDMetal.bundle` + `nvd-metal-test`:**
   ```sh
   bash tools/build-metal.sh
   ```
   Result: exit `0`, 0 warnings, `Info.plist: OK`.

2. **Code-signature & dynamic dependency verification:**
   ```sh
   codesign --verify --deep --strict --verbose=2 "$HOME/nvd-build/NVDMetal.bundle"
   otool -L "$HOME/nvd-build/NVDMetal.bundle/Contents/MacOS/NVDMetal"
   ```
   Result: exit `0` (`valid on disk`, `satisfies its Designated Requirement`); only Apple system
   frameworks/libraries dynamically linked (`librmapi.a`, `libnvd_air.a`, Mesa NIR/NAK/nil are
   all statically linked).

3. **`userspace/rmapi` Rust test suite:**
   ```sh
   cd userspace/rmapi && CARGO_TARGET_DIR="$HOME/nvd-build/rmapi" cargo test
   ```
   Result: exit `0` — `4/4` `librmapi` tests + `4/4` `nvd-uapi` tests passed.

4. **Sandboxed offline `NVDMetal.bundle` test (IOKit opens denied):**
   ```sh
   sandbox-exec -p '(version 1) (allow default) (deny iokit-open)' \
     "$HOME/nvd-build/nvd-metal-test" \
     "$HOME/nvd-build/NVDMetal.bundle/Contents/MacOS/NVDMetal"
   ```
   Result: exit `0`:
   ```text
   ==> [9/9] Turing TU106 RMAPI-mock QMD v2.2 & GPFIFO pushbuffer verification
     device.name = NVIDIA GeForce RTX 2060 (RMAPI-Mock) (hClient=0x20000001, hVaspace=0x20000004, hUsermode=0x20000005)
     sub0 pushbuf: 30 dwords @ GPU VA 0x1000048000 (gp_entry=0x0000781000048000)
       NVC5B5 copy: src=0x1000010040 -> dst=0x1000020080, len=256 B, launch=0x385
       NVC5B5 fill: dst=0x1000030000, const=0xcdcdcdcd, launch=0x585
       NVC5C0 disp: INVAL=0x1011, SEND_PCAS_A->QMD=0x1000088000, SEND_SIGNALING_PCAS_B=0x3
       NVC56F sem : va=0x1000043000, payload=1 (sub1=2), exec=0x01100001
     decoded QMD v2.2 @ 0x1000088000:
       program_va=0x1000000000 (verified 272 B SM75 SASS), gprs=24, smem=512 B (cfg min=9/tgt=9/max=17), barriers=0
       grid=4x2x1, block=64x1x1, release0(va=0x1000043010, payload=1)
       cb0(valid=1, va=0x10000c8000, size=256 B) = [0x1000010000, 0x1000020000, 0x1000030000]
   PASS: all NVDMetal bundle, SM 75 SASS, Mesa nil layout, and Turing QMD/pushbuf assertions succeeded!
   ```

*(Unverified on live hardware: no GPU commands were submitted to the physical RTX 2060 TU106 in this milestone.)*

---

## 4. Remaining Gaps Before First Live Compute Dispatch on RTX 2060

1. **Kernel RM uAPI & Channel Kickoff (`kernel/kext/NVDCore`):**
   `NVDUserClient::externalMethod` must wire `nvd-uapi` selectors (`RmAlloc`, `RmControl`,
   `RmMapMemory` + `clientMemoryForType`, `RmMapMemoryDma`) to `nv-core::rmapi::ControlNode`
   and bind a live `TURING_CHANNEL_GPFIFO_A` (`0xC46F`) + `TURING_COMPUTE_A` (`0xC5C0`) +
   `TURING_DMA_COPY_A` (`0xC5B5`) channel with `NVC461` (`TURING_USERMODE_A`) doorbell MMIO.
2. **Channel Kickoff / Schedule Control:**
   Implemented and exercised offline in M5e: TSG schedule `0xA06C_0101` and
   token query `0xC36F_0108` now run through both transports, with no CID
   fallback. Physical Turing queue startup remains unverified.
3. **Channel Init Synchronization & Ring Recycling:**
   M5e rings the init doorbell and waits for GPGET, and synchronous submissions
   require actual completion before the next reuse; timeout retires the queue.
   Asynchronous fence-based recycling and physical validation remain pending.
4. **Block-Linear Texture DMA Transfers:**
   `rmapi_texture_upload`/`download` currently update a linear host shadow buffer; live GPU
   textures should issue `NVC5B5` pitch <-> block-linear copies using `tex->layout` (`tile_mode`,
   `gob_height`, `size_B`).
5. **Asynchronous `waitUntilCompleted` / OS Events:**
   `rmapi_submit` currently polls synchronously in live mode; production Metal command buffers
   should decouple `commit` from `waitUntilCompleted` using `AllocOsEvent` / `IODataQueue`
   notifications and `NVC56F` non-stalling interrupts.
