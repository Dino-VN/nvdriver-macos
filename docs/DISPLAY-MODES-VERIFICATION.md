# Display modes: offline verification, 2026-12-10

NVDCore publishes progressive EDID timings in `NVDDisplayModes` and accepts
`NVDCoreSetDisplayMode` from the sibling NVDFramebuffer. The framebuffer
serves the EDID, reports these timings and updates its current mode and
synthetic VBL interval from the active NVDCore display snapshot.

The pending C57D packet corrections use the R580 `clc57d.h` fields and the
earlier TU106 traces recorded in [M4D-DISPLAY-WIRE.md](M4D-DISPLAY-WIRE.md):
format mask `0x1ffff`, width-dependent fetch bounds, output scaler tap
declaration `0x1004`, and omission of `RASTER_VERT_BLANK2`.
No new hardware measurement was performed in this pass.

Review fixes:

- Enumeration and mode requests stay within the trained DP link bandwidth.
  A mode switch never calls DP_CTRL or enables SOR flush.
- Both scanout allocations and their ContextDMA descriptors are reused.
  Pitch remains fixed; timings that require a wider pitch or more bytes than
  either allocation are rejected before PUT. The previous resize path could
  readopt the boot surface with an overlapping descriptor while leaving the
  other flip buffer too small.
- EDID mode order stays stable across switches. Repeated 1080p/720p changes
  preserve pitch, both buffers and the mode list in the host mock.
- A Window failure before its own PUT still requires reset if Core PUT has
  already succeeded. Subsequent submissions stop; stale NVDCore display
  properties are withdrawn. A Core failure before PUT preserves the old mode.
- DDC block numbers are checked before multiplying by 128, avoiding index
  wraparound on an oversized request.

## Commands and results

All outputs are on APFS under `$HOME/nvd-build`.

| Command | Result |
| --- | --- |
| `CARGO_TARGET_DIR="$HOME/nvd-build/nv-display" "$HOME/.cargo/bin/cargo" test --manifest-path kernel/nv-display/Cargo.toml` | 25 passed; includes repeated resolution changes, oversized scanout rejection, and partial Core/Window submission. |
| `CARGO_TARGET_DIR="$HOME/nvd-build/nv-xnu-host" "$HOME/.cargo/bin/cargo" test --manifest-path kernel/nv-xnu/Cargo.toml` | 22 passed. |
| `bash tools/build-kext.sh --verify --with-firmware` | Passed; 437/437 symbols, no SIMD/MMX/red-zone findings. Rust reports an existing future-compatibility warning in nightly `core`. |
| `bash tools/build-fb-kext.sh --verify` | Passed; 370/370 symbols, no SIMD/MMX/red-zone findings. |
| `bash tools/build-accel-kext.sh --verify` | Passed; 343/343 symbols, no SIMD/MMX/red-zone findings. |
| `bash tools/build-accel2-kext.sh --verify` | Passed; 454/454 symbols and all measured vtable checks. This experimental kext is a separate build, outside the staged package. |
| `bash tools/build-metal.sh` | Built and ad-hoc signature verified. |
| `sandbox-exec -p '(version 1) (allow default) (deny iokit-open)' "$HOME/nvd-build/nvd-metal-test" "$HOME/nvd-build/NVDMetal.bundle/Contents/MacOS/NVDMetal"` | All 9 offline phases passed, including mock dispatch, AIR→NIR→NAK→SM75 and nil layout checks. Live queue scheduling/token behavior remains unverified. |
| `CARGO_TARGET_DIR="$HOME/nvd-build/nvd-smi" "$HOME/.cargo/bin/cargo" build --release --manifest-path userspace/tools/nvd-smi/Cargo.toml` | Passed. |
| `xcrun clang -Wall -Wextra -Werror -O2 userspace/tools/nvd-fwload/nvd_fwload.c -framework IOKit -framework CoreFoundation -o "$HOME/nvd-build/nvd-fwload"` | Passed. |
| `PKGROOT="$HOME/nvd-build/pkgroot-display-modes-safe" bash package/stage.sh --no-build --require-firmware` | 12 files staged and SHA256SUMS verified; Metal signature verified. |
| `bash package/install.sh --dry-run --pkgroot "$HOME/nvd-build/pkgroot-display-modes-safe" --volume-root "$nvd_modes_test_volume"` | Passed on a fresh empty APFS directory created with `mktemp -d "$HOME/nvd-build/display-modes-dryrun.XXXXXX"`; no install or kmutil rebuild. This does not check conflicts on the live system volume. |
| `git diff --check` | Passed. |

`xcrun dwarfdump --uuid` on the staged binaries reports:

- NVDCore: `73F8382C-1BC8-3B12-BB36-BDB521A6EF2E`.
- NVDFramebuffer: `F4F22EF2-8FEC-327C-83A8-538588FF5026`.

## Hardware validation pending

The package is at `$HOME/nvd-build/pkgroot-display-modes-safe`.
Installation and AuxKC rebuild require explicit user approval under
[AGENTS.md §2](../AGENTS.md). No sudo, install, unload, firmware upload,
boot-argument/NVRAM change or GPU access was performed in this pass.

After an approved installation and reboot, verify the loaded UUIDs, capture
`NVDDisplay`, `NVDDisplayModes` and `NVDDisplayDiagnostics` with `ioreg`, then
test a mode that fits the existing link. Physical mode switching, scanout
after the new Core packet and reconnect recovery remain unverified.

## Post-install read-only check

After the user's installation, `kmutil showloaded --list-only` confirmed the
staged NVDCore and NVDFramebuffer UUIDs above are loaded. `sysctl -n
kern.boottime kern.bootargs` reported a 2026-12-10 13:21:15 boot with
`nvdbringup=0 nvddisp=1 nvdfb=1`. `ioreg -r -c NVDFramebuffer -d 1 -a`
reported `NVDStage=1`; `ioreg -r -c NVDCore -d 1 -a` had no `NVDDisplay`,
`NVDDisplayModes` or `NVDDisplayDiagnostics`. Stage 2 remains pending an
explicit firmware upload. No hardware operation was issued during this check.
