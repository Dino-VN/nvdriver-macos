# M5f: kernel GPU RM bridge (live memory probe passed)

The live Metal probe stopped at `RmAlloc(0x90f1)` with
`NV_ERR_NOT_SUPPORTED`. The old user client implemented host bookkeeping,
telemetry and CPU-only system allocations, not a GPU memory/channel bridge.

The staged kernel path adds:

- A private GSP root per promoted user-client root, with mirrored device and
  subdevice objects and root teardown on close. Public handles stay scoped to
  their owning connection. Unconfirmed teardown retains backing mappings.
- A bounded CPU-visible VRAM heap removed from the display heap before display
  startup. Its upper bound leaves room for the existing BAR1 readback probe;
  physical GPU VM and display allocations cannot overlap.
- Four-level TU106 MMU v2 page directories, the R580 184-byte
  `VASPACE_COPY_SERVER_RESERVED_PDES` payload, upstream `v2_map` page-table
  operations, framebuffer flush and per-PDB TLB invalidation. Partial table
  publication stays retained until confirmed RM root teardown.
- DMA-prepared contiguous system backing, per-object CPU/VRAM mappings and
  owned GPU VA mappings. MMIO doorbells use inhibited cache; VRAM maps use WC
  only inside the identity aperture that display actually verified.

Sources: `reference/nvdriver/src/nvidia/kernel/ga10x_mem.rs`,
`ga10x_objects.rs`, `gsp_route.rs`, and upstream
`core/nv-core/src/mmu/v2_map.rs`. No upstream core files are edited.

Channel and GR context resource setup is the next integration layer. The
installed kernel passed the live memory probe described below. Compute channel allocation,
TSG and GR context/golden initialization remain unsupported. Before enabling
channels, the userspace USERD allocation also needs the VRAM backing required
by the reference channel path.

## Verification (2026-12-10)

| Command | Result |
| --- | --- |
| `CARGO_TARGET_DIR="$HOME/nvd-build/nv-xnu-host" "$HOME/.cargo/bin/cargo" test --manifest-path kernel/nv-xnu/Cargo.toml` | 31 passed, including wire-to-manager mappings, failed publication retention, root ownership, cache policy and display heap coexistence. |
| `bash tools/build-kext.sh --verify --with-firmware` | Built; 438/438 symbols resolved; no SIMD/MMX or red-zone findings. Existing nightly core future-compatibility warning remains. |
| `bash tools/build-metal.sh` | Bundle and probes built. |
| `sandbox-exec -p '(version 1) (allow default) (deny iokit-open)' "$HOME/nvd-build/nvd-metal-test" "$HOME/nvd-build/NVDMetal.bundle/Contents/MacOS/NVDMetal"` | All 9 phases passed, including 1,100 mock submissions across ring wrap and timeout/init rejection cases. |
| `sandbox-exec -p '(version 1) (allow default) (deny iokit-open)' "$HOME/nvd-build/nvd-metal-compute" --offline "$HOME/nvd-build/NVDMetal.bundle/Contents/MacOS/NVDMetal"` | 2 mock submissions completed, token `0x5a0001`, zero timeouts; GPU arithmetic not tested. |
| `git diff --check`, shell syntax and changed kernel Rust formatting checks | Passed. |

Staged using:

```sh
PKGROOT="$HOME/nvd-build/pkgroot-gpu-vm-bridge" \
  bash package/stage.sh --no-build --require-firmware
```

The 12-file package includes firmware; SHA256SUMS and the Metal bundle
signature passed verification. NVDCore UUID:
`59A7CBF2-6A6A-342E-A1A4-5F2156B2E55F`.
Installer `--dry-run --pkgroot "$HOME/nvd-build/pkgroot-gpu-vm-bridge"
--volume-root <empty-temporary-APFS-directory>` passed. This did not check
conflicts on the running system, install files or rebuild AuxKC.

## Next hardware gate

The user approved installation and AuxKC rebuild. On 2026-12-10 at 14:45,
the fixed-scope coordinator script `/tmp/nvd-approved-install.sh` installed
only the staged NVD artifacts and ran the same explicit three-kext
`kmutil create -n aux -z --allow-missing-kdk --no-variant-extension --force
-V release` command as `package/install.sh`, with the BootKC, SystemKC and
AuxKC paths. It exited 0. The broad third-party Info.plist scan was omitted
to respect the source restrictions; other vendor artifacts were not inspected.

Existing NVD artifacts were backed up under
`/var/backups/nvdriver-macos-20261210-144532`. Running `shasum -a 256 -c
/Users/dino/nvd-build/pkgroot-gpu-vm-bridge/SHA256SUMS` from `/` confirmed all
12 installed files. `xcrun dwarfdump --uuid` confirmed the installed NVDCore
UUID above. AuxKC was written at 14:45:38 (3,194,880 bytes).
`kmutil inspect --no-variant-extension -A
/Library/KernelCollections/AuxiliaryKernelExtensions.kc --show-kext-uuids
--show-extension-info` confirmed the new NVDCore UUID in the rebuilt AuxKC,
along with NVDFramebuffer and NVDAccel.
`kmutil showloaded -b org.nvdriver.NVDCore` still reported old UUID
`73F8382C-1BC8-3B12-BB36-BDB521A6EF2E`; no unload or reboot was performed.

Current boot arguments retain `nvdbringup=0`. After reboot, verify that the
new NVDCore UUID is loaded, then perform normal level-9 firmware startup
(`sudo /usr/local/bin/nvd-fwload --level 9`) before running:

```sh
"$HOME/nvd-build/nvd-metal-compute" --memory-only \
  "$HOME/nvd-build/pkgroot-gpu-vm-bridge/Library/GPUBundles/NVDMetal.bundle/Contents/MacOS/NVDMetal"
```

This probe opens NVDCore, creates a VASpace, uploads/reads back shader memory
and maps five shared buffers with distinct aligned 40-bit GPU addresses.
It creates no command queue and submits no GPU work. A memory-only pass is
required before channel/GR integration; compute execution remains unverified.

After the user's reboot, `kmutil showloaded -b org.nvdriver.NVDCore` at
18:36 confirmed the new UUID `59A7CBF2-6A6A-342E-A1A4-5F2156B2E55F`
was loaded. `/usr/local/bin/nvd-smi --json` identified TU106 `10de:1f08`,
but reported zero VRAM capacity and null sensor values with `nvdbringup=0`.
Level-9 firmware startup and the memory-only probe had not yet been run.

## Live memory verification

The user explicitly approved firmware level 9 and the memory test.
`sudo /usr/local/bin/nvd-fwload --level 9` exited 0, staging 30,483,544 bytes
in 30 chunks. `/usr/local/bin/nvd-smi --json` then reported 6,144 MiB VRAM,
live temperature (57 C, then 53 C), graphics clock 300 MHz and memory clock
405 MHz. Telemetry remained available after the probe exited.

The exact memory-only command above exited 0:

```text
Mode: LIVE GPU; device: NVIDIA GeForce RTX 2060 (RMAPI)
PASS: live VASpace, shader upload/readback and 5 shared buffer mappings; compute NOT submitted
```

This confirms that the original VASpace initialization rejection is resolved
on TU106 with the new kernel. It validates host access/readback and creation
of GPU mappings, not GPU execution through those mappings. GR context, TSG,
channel activation and compute arithmetic remain unfinished. No full live
compute probe was run.
