# TU106 GSP-RM Firmware (`gsp_tu10x.bin`)

This document records the clean-room source, pinned SHA-256 checksums, ELF64 section layout, Radix3 page-table geometry, and planned `NVDCore.kext` resource bundling for NVIDIA Turing (TU106 / RTX 2060, PCI `10de:1f08`) GSP-RM firmware.

---

## 1. Embedded vs. External Firmware Split

`core/nv-core` already embeds the MIT-licensed Turing companion microcodes in [gsp_ucode.rs](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/gpu/gsp_ucode.rs):

| Component | `core/` Symbol | `580.178.04` Size | `580.196.07` Size | Purpose |
|---|---|---|---|---|
| GSP RISC-V bootloader | `bootloader_for(Tu10x)` (`gsp_rm_boot_tu10x.bin`) | 4,096 B | 4,096 B | Version 4 (`code/data/manifest = 0`), boots GSP RISC-V |
| SEC2 HS Booter Load | `booters_for(Tu10x, rel).0` (`booter_load_tu102.bin`) | 59,272 B | 59,784 B | Authenticates & copies GSP ELF into WPR2 |
| SEC2 HS Booter Unload | `booters_for(Tu10x, rel).1` (`booter_unload_tu102.bin`) | 39,304 B | 40,328 B | Clean WPR2 teardown on unload/suspend |
| Falcon generic BL | `FALCON_BL_TU102` (`falcon_bl_tu102.bin`) | 768 B | 768 B | Loads on-card VBIOS FWSEC V2 on GSP Falcon |

Only the external NVIDIA-signed ELF64 GSP-RM container **`gsp_tu10x.bin`** (~30.5 MiB) is needed at runtime. It is **never committed to git** and lives on APFS under `$HOME/nvd-build/firmware/`.

---

## 2. Official Source & Pinned SHA-256 Checksums

Source repository: [`github.com/nvdriver/nvdriver-firmware`](https://github.com/nvdriver/nvdriver-firmware) (x86_64 Linux release archives).

### 2.1 Primary R580 Baseline: `580.178.04` (`linux-v580.178.04`)

Release URL prefix: `https://github.com/nvdriver/nvdriver-firmware/releases/download/linux-v580.178.04/`

| Artifact | Size (bytes) | SHA-256 |
|---|---:|---|
| `nvidia-linux-x86_64-580.178.04-firmware.tar.zst` | 81,649,171 | `90fb51959d7363dc9f6c9d2944a9a5f1e648b674ccd7b88a1b1649ff3bcc1919` |
| `nvidia-linux-x86_64-580.178.04-firmware.json` | 92,414 | `1b7531a1369ad472f0be669029830b4fde87be07b61ff8cf26dbc206e4d5947a` |
| `files/firmware/gsp_tu10x.bin` (extracted) | 30,483,544 | `369602eb3c63a398c0532052317938389a3d29e0f5660179dd15b47cda177df2` |

### 2.2 Alternate R580 Release: `580.196.07` (`linux-v580.196.07`)

Release URL prefix: `https://github.com/nvdriver/nvdriver-firmware/releases/download/linux-v580.196.07/`

| Artifact | Size (bytes) | SHA-256 |
|---|---:|---|
| `nvidia-linux-x86_64-580.196.07-firmware.tar.zst` | 81,617,351 | `ca28e5f47b7ef83f2af81018666a87d813cb7d075fd44649723a6e3b438dcca5` |
| `nvidia-linux-x86_64-580.196.07-firmware.json` | 92,414 | `f64f2971cd71e05e263f38b827e104230fd71ee8ce7b560a8f602611167e9b61` |
| `files/firmware/gsp_tu10x.bin` (extracted) | 30,499,928 | `92dcc3062da0f452cddbeba97cab1ab89f4b8aec90a5df704d5fdea73665aab9` |

---

## 3. ELF64 Section Offsets & Sizes

Measured from the verified containers via `userspace/tools/nvd-fwcheck`:

### 3.1 `580.178.04/gsp_tu10x.bin` (30,483,544 B / `0x1d12458`, `e_shoff = 0x1d121d8`, 10 sections)

| Index | Section | Type | File Offset | Size (bytes) | Size (hex) | SHA-256 |
|---:|---|---|---:|---:|---:|---|
| 0 | `<null>` | `0` | `0x0` | 0 | `0x0` | — |
| 1 | `.fwimage` | `1` | `0x40` | 30,469,792 | `0x1d0eea0` | `3a2b48cedd9d4b0fae938c774e5a084ea1241bcd5891f105d0f262050ee87c89` |
| 2 | `.note.gnu.build-id` | `7` | `0x1d0eee0` | 36 | `0x24` | — |
| 3 | `.fwversion` | `1` | `0x1d0ef04` | 11 | `0xb` | `"580.178.04\0"` (`cda1cb491ce1306f...`) |
| 4 | `.fwsignature_ga100` | `1` | `0x1d0ef0f` | 4,096 | `0x1000` | — |
| 5 | `.fwsignature_tu11x` | `1` | `0x1d0ff0f` | 4,096 | `0x1000` | — |
| 6 | **`.fwsignature_tu10x`** | `1` | `0x1d10f0f` | **4,096** | `0x1000` | `70bc1d5857061e170cb6faea6be4eb9ac69bbc7f756d41be64894e7f3836e797` |
| 7 | `.symtab` | `2` | `0x1d11f10` | 96 | `0x60` | — |
| 8 | `.strtab` | `3` | `0x1d11f70` | 493 | `0x1ed` | — |
| 9 | `.shstrtab` | `3` | `0x1d1215d` | 123 | `0x7b` | — |

### 3.2 `580.196.07/gsp_tu10x.bin` Key Sections (30,499,928 B / `0x1d16458`, `e_shoff = 0x1d161d8`, 10 sections)

- `.fwimage`: `off = 0x40`, `size = 30,486,176` B (`0x1d12ea0`), `sha256 = 738f1b353db7eedfa564ad349e50cda5b5a7184c64405115464b183ad9f0a3bd`
- `.fwversion`: `off = 0x1d12f04`, `size = 11` B (`"580.196.07\0"`)
- `.fwsignature_tu10x`: `off = 0x1d14f0f`, `size = 4,096` B (`0x1000`), `sha256 = c541989142e484eb2fd15bf7e40145c6e66fd6e261ab1e9743c0775eec2fb9e6`

---

## 4. Radix3 Page-Table Geometry (`GspRadix3Layout`)

Computed by [`GspRadix3Layout::compute`](file:///Volumes/Data/Projects/nvdriver-macos/core/nv-core/src/gpu/gsp_boot.rs#L636-L659) (`4096`-byte pages, 512 8-byte little-endian device addresses per page):

| Metric | `580.178.04` | `580.196.07` | Notes |
|---|---:|---:|---|
| `.fwimage` bytes (`size_of_radix3_elf`) | 30,469,792 | 30,486,176 | Passed as `GspFwWprMeta::size_of_radix3_elf` |
| `num_pages` | 7,439 | 7,443 | `ceil(fwimage_len / 4096)`; 352 B tail padding in last page |
| `lvl0_pages` | 1 | 1 | Offset `0x0000` (1 entry pointing to `lvl1`) |
| `lvl1_pages` | 1 | 1 | Offset `0x1000` (15 entries pointing to `lvl2[0..15]`) |
| `lvl2_pages` | 15 | 15 | Offset `0x2000` (`15 * 512 = 7,680` PTE slots) |
| `pt_bytes` | **69,632** (`0x11000`) | **69,632** (`0x11000`) | `(1 + 1 + 15) * 4096 = 17` 4 KiB pages |
| Data payload pages bytes | 30,470,144 | 30,486,528 | `num_pages * 4096` |
| `total_bytes()` (`pt_bytes + data`) | **30,539,776** (`0x1d20000`) | **30,556,160** (`0x1d24000`) | Total sysmem backing `.fwimage` + Radix3 PTs |

On XNU (`AppleVTD` active), the 17 Radix3 page-table pages (`69,632` B) are allocated as one wired coherent `IOBufferMemoryDescriptor` mapped via `IODMACommand`, while the `7,439` `.fwimage` data pages are allocated as non-contiguous 4 KiB wired pages (or `<= 2 MiB` segments) and populated into level-2 PTEs via `GspRadix3Layout::build_page_tables` using IOVAs from `IODMACommand::gen64IOVMSegments`.

---

## 5. Fetch & Validation Tools

- **Fetch & verify script**: [tools/fetch-firmware.sh](file:///Volumes/Data/Projects/nvdriver-macos/tools/fetch-firmware.sh)
  - Downloads `nvidia-linux-x86_64-<version>-firmware.{tar.zst,.tar.zst.sha256,.json}` into `$HOME/nvd-build/cache/nvdriver-firmware/<version>/`.
  - Verifies archive SHA-256 + byte size, manifest JSON SHA-256 + byte size, and extracted `gsp_tu10x.bin` SHA-256 + byte size before atomically installing to `$HOME/nvd-build/firmware/gsp_tu10x.bin` (plus `$HOME/nvd-build/firmware/<version>/`).
  - Never uses `sudo`, never writes to `/Library/` or `/System/`, and uses either `zstd` or Python `zstandard` inside `$HOME/nvd-build/venv`.
- **ELF64 + Radix3 validator**: [userspace/tools/nvd-fwcheck/src/main.rs](file:///Volumes/Data/Projects/nvdriver-macos/userspace/tools/nvd-fwcheck/src/main.rs)
  - Uses `nv_core::gpu::gsp_image::GspFirmware`, `GspRadix3Layout`, `boot_payload_sizes`, and `prepare_gsp_boot` to verify `.fwversion`, `.fwimage`, `.fwsignature_tu10x`, Radix3 level 0/1/2 PTE construction over scattered 2 MiB `PageRun`s, and TU106 WPR2 compatibility.

---

## 6. Bundling Plan for `build-kext.sh` (`NVDCore.kext/Contents/Resources/`)

When M1 firmware loading is wired into `NVDCore`:

1. **Build-time staging in `tools/build-kext.sh`**:
   - Keep `gsp_tu10x.bin` out of git and out of `/Volumes/Data`.
   - When `$NVD_BUILD/firmware/gsp_tu10x.bin` exists (or when `--with-firmware` is passed after running `tools/fetch-firmware.sh` + `nvd-fwcheck`), `build-kext.sh` will create `$KEXT_BUNDLE/Contents/Resources/` on APFS (`$HOME/nvd-build/NVDCore.kext/Contents/Resources/`) and install:
     - `gsp_tu10x.bin` (copied with `0644` permissions; optionally accompanied by `licenses/` from `$NVD_BUILD/firmware/<version>/licenses/` for redistribution compliance).
2. **Kernel-side retrieval via `OSKextRequestResource`**:
   - Declared in `<libkern/OSKextLib.h>` (`com.apple.kpi.libkern`):
     ```cpp
     OSKextRequestResource("org.nvdriver.NVDCore", "gsp_tu10x.bin", callback, context, &tag);
     ```
   - **Boot deadlock rule**: Do **not** wait for `OSKextRequestResource` inside `IOService::start()` (early boot `start()` blocks `kextd`, which must be running to fulfill the request). Trigger `OSKextRequestResource` asynchronously from a deferred `thread_call` or on first `NVDUserClient::open` / bring-up request, and handle `kOSKextReturnStopping` / `kOSKextReturnTimeout` cleanly in the callback.
   - Inside the callback, pass the `OSData *` bytes to `nv-xnu` -> `nv_core::gpu::gsp_image::GspFirmware::parse`, verify `.fwversion` and `.fwsignature_tu10x`, stream `.fwimage` into `7,439` non-contiguous 4 KiB DMA pages + `69,632` B Radix3 page tables, and release the `OSData` buffer before booting GSP-RM.
