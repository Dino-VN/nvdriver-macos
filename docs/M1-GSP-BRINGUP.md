# M1a TU106 GSP-RM bring-up

The target is the RTX 2060 TU106 (PCI `10de:1f08`) on Intel macOS. The worker uses the R580 `580.178.04` booters and firmware ABI.

## Boot arguments

| Argument | Behavior |
|---|---|
| `-nvdoff` | Rejects the match in `probe()` and prevents startup. |
| `nvdbringup=0` (default) | Reads PCI configuration and probes BAR0 if PCI memory decode is already enabled. The probe performs zero PCI config or MMIO writes. |
| `nvdbringup=1..8` | Boots GSP, waits for `GSP_INIT_DONE`, retrieves `GET_GSP_STATIC_INFO`, and tears down the diagnostic session. |
| `nvdbringup=9` | Retains the GSP session after `GET_GSP_STATIC_INFO` until `IOService::stop()`. |
| `nvdbug=<level>` | Alias used when `nvdbringup` is absent. Values outside 0–9 select level 0. |

## XNU and GSP lifecycle

- The HAL exposes PCI config access, BAR0 uncached and BAR1 write-combined mapping with uncached fallback, volatile MMIO, monotonic time and delays, plus sleepable and interrupt-safe locks. A level-9 session attaches a disabled MSI/MSI-X event source for future dispatch. Boot and unload poll the shared queues.
- The request worker uses `OSKextRequestResource` for `Contents/Resources/gsp_tu10x.bin`. The callback copies the resource before handing it to the boot worker. Service stop cancels pending work and waits for active work before closing its PCI provider. The host tests inject an ELF and VBIOS through a mock HAL.
- Coherent buffers return both a CPU pointer and a device address. `IODMACommand` uses the provider's mapper when published and the system mapper otherwise. All programmed addresses come from validated 40-bit IOVA segments. The firmware image uses wired 4 KiB pages in chunks of up to 2 MiB, with the IOVAs encoded in the three Radix3 levels.
- The worker validates `PMC_BOOT_0` and `PMC_BOOT_42`, rejects an existing WPR2, reads the PROM, and stages LibOS2, queue headers, WPR2 metadata, and FWSEC. It programs and reads back `0x100c10` before enabling bus mastering. FWSEC-FRTS runs on GSP and the TU102 Booter Load runs on SEC2. The R580 queues use the shared producer and consumer indices in `nv-core`'s `Queues` layout.
- With GOP preservation enabled, the CPU sequencer retains the PDISP bit in `NV_PMC_ENABLE`. The client heap starts at or above 16 MiB, and the GSP carveouts are placed above the reserved GOP range. The firmware's effect on scanout is unverified.
- Teardown requests `UNLOADING_GUEST_DRIVER`, checks the suspend mailbox, and runs FWSEC-SB and Booter Unload when WPR2 is active. The driver checks WPR2, resets both falcons, confirms bus mastering is disabled, and clears the flush register before releasing DMA. Failed quiescence quarantines the prepared mappings and blocks further active boots in the loaded driver.

The Turing register and queue sequences follow `reference/nvdriver/src/nvidia/kernel/ga10x_gsp.rs`. Firmware parsing, layout and wire encodings come from `core/nv-core`.

## Verification

```sh
PATH="$HOME/.cargo/bin:$PATH" CARGO_TARGET_DIR="$HOME/nvd-build/nv-xnu-host" \
    cargo test --manifest-path kernel/nv-xnu/Cargo.toml
bash tools/build-kext.sh --verify
```

- Host tests passed (5/5). They cover the level-0 probe, pre-existing WPR2, the full boot and unload sequence, diagnostic-level cleanup, and quarantine on either an unload RPC or Booter Unload failure. The boot mock reads FWSEC data, Radix3 page tables and LibOS2 queues through device addresses distinct from CPU tokens.
- The x86_64 kext built under `$HOME/nvd-build`. `plutil` accepted the plist, `kmutil libraries` resolved all 338 symbols, and `OSBundleLibraries` matched the public IOPCIFamily, IOKit, libkern, and Mach dependencies. The archive and kext each had zero XMM/YMM/ZMM, MMX, and red-zone findings. The Rust nightly retained the M0 future-compatibility warning from its rebuilt `core` crate.

## Live validation

The coordinator needs the matching signed R580 resource in the test bundle and a recovery path for the single-display host. Begin with a level-0 attachment to verify IOKit matching and BAR0 reads. Resource delivery on Tahoe, AppleVTD DMA, FWSEC and both booters, GSP readiness, GOP scanout across boot and unload, and clean hardware teardown remain unverified. The scope ends with GSP static info and the teardown path. BAR1 page-table setup, RM object allocation, and display interrupt dispatch are follow-on work.
