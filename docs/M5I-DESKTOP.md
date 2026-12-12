# Desktop Metal on TU106, 2026-12-12

Target host runs macOS 25G342 x86_64 with IOAcceleratorFamily2 487.4.4.
**WindowServer is still using software composition.** The live tests used
the existing NVDAccel2 service and a locally built NVDMetal bundle.

## Evidence from the current boot

- `ioreg -a -r -c NVDCore -d 1` shows a 64 MiB BAR1 identity map and
  a 1920 × 1080, 60 Hz scanout with 8192-byte stride. This supersedes the
  older BAR1 failure for this boot.
- `ioreg -r -c NVDAccel2 -d 3 -l` shows NVDMetal plugin properties and
  no WindowServer client at the time of inspection. The system path
  `/Library/GPUBundles/NVDMetal.bundle` was absent.
- SkyLight selected the software compositor at 13:41:09.947. Firmware
  staging began at 13:43:44 and BAR1 became available at 13:43:45.711.
  The time gap alone does not establish the cause of software fallback.

```sh
/usr/bin/log show --last boot --style compact --predicate \
  '(process == "kernel" AND (eventMessage BEGINSWITH "NVD" OR eventMessage CONTAINS "Stage 2 BAR1")) OR process == "nvd-fwload" OR (process == "WindowServer" AND eventMessage CONTAINS[c] "compositor activated")'
```

## Native rendering

Two approved runs used the following command. Both exited 0. The second
included the viewport and inline data test.

```sh
"$HOME/nvd-build/nvd-metal-render" --accel2 \
  "$HOME/nvd-build/NVDMetal.bundle/Contents/MacOS/NVDMetal"
```

- BGRA8/RGBA8 clears, guard bytes, IOSurface row padding, drawable callback
  ordering and rejection before presentation passed. Source-over blended
  205 pixels. These callbacks used probe drawables.
- Two changing IOSurface sources were refreshed at commit. Each of two
  frames matched all 703 pixels after 28 clipped triangle strips. Aliased
  input/output and a 29th draw were rejected without publishing pixels.
- An offset viewport intersected a scissor. Inline vertex and fragment data
  survived mutation of the caller's buffers and an autorelease pool drain
  with unretained references. Exactly 120 pixels turned green and 583 stayed
  unchanged. The tested bundle executable had SHA-256
  `66c88316a2e2a625e9da4ded8e0c1261b4eab8096a2825ed32f3be7a8cc2880b`.
- Fragment position uses AIR `air.position` and NIR `load_frag_coord`.
  Viewport state follows Mesa `nvk_cmd_draw.c:2588-2657` and `clc597.h`.
  Sampling still uses CPU staging, one texture per draw, one output
  IOSurface per command buffer and synchronous fences. No desktop
  throughput or scanout timing was measured.

## Kernel changes awaiting live verification

- The level-9 core publishes `NVDMetalReady` only with usable GPU heaps
  and an active BAR1-visible VRAM scanout. The same PCI provider's
  NVDAccel2 checks it on startup and on display transitions. Publishing
  the plugin requires the existing `nvdaccel2=1` and `nvdmetal2=1` opt-ins.
  Property notifications have no verified effect on an existing login.
- `bash tools/build-kext.sh --early-firmware --verify` creates a separate
  `$HOME/nvd-build/early/NVDCore.kext`. It checks the TU10x SHA-256 against
  [the pinned releases](FIRMWARE.md), embeds the ELF locally and checks
  the linked bytes. At level 9 with display enabled the ordinary boot worker
  can start without the userspace upload. This costs about 30 MB of resident
  image data. The normal staging script excludes this variant. Neither
  boot ordering nor AuxKC admission of this larger binary is established.
- GR channel and group retirement follows nvdriver
  `ga10x_objects.rs::{chan_release,tsg_release,unmap_ctx_bufs}`.
  A confirmed group FREE unmaps its private contexts before recycling
  VRAM. Global mappings live in the VASpace. Failed invalidation blocks
  further allocations and preserves backing until root teardown.
- [IOAccel2](IOACCEL2-DESIGN.md) includes system-backed IOSurface
  resources, [task mappings](IOACCEL2-MAP.md) and a single experimental
  [display pipe](IOACCEL2-PIPE.md). The pipe requires a separate
  `nvddisplaypipe=1` opt-in. It copies one full-frame BGRA image on the CPU.
  Type 0 stays disabled after the earlier panic. Type 8 uses separate
  RM address spaces. Hardware event barriers, GPU page flips and the
  additional family paths SkyLight may need remain unverified.

Desktop acceptance requires a boot with the intended artifacts, evidence
that WindowServer actually selects Metal on NVDAccel2, and stable window
compositing and presentation across repeated redraws and display changes.
No system files, boot settings or loaded kexts were changed in these tests.

## Verification

| Command | Result |
| --- | --- |
| `bash tools/verify-all.sh` | 12 groups passed. Includes 39 nv-xnu, 25 nv-display and 5 AIR tests. Upstream Rust suites retain their ignored tests. |
| `bash tools/verify-all.sh --quick` | After adding device-created shader-read RGBA8/BGRA8 texture uploads, 11 groups passed, upstream core skipped. The new path was tested offline only. |
| `nvd-metal-triangle --offline` in the verification harness | Decoded default and offset viewports, reversed depth, inline data, rejected NaN, and verified compute CB0 reuse at slot zero after 512 draws. |
| `cargo test --manifest-path kernel/nv-xnu/Cargo.toml` in the harness | Includes 64 create/free cycles reusing VRAM and GPU addresses, two concurrent groups, and failed invalidation with backing retained. |
| `bash tools/build-kext.sh --verify` and `--early-firmware --verify` | Normal 442/442 and early 443/443 imports resolved. The early build verified 30,483,544 linked firmware bytes. Neither was loaded. |
| `bash tools/build-accel2-kext.sh --verify` | 573/573 imports and 66/66 inherited system-memory slots matched on 25G342. |
| `python3 tools/check-desktop.py --self-test` and `python3 tools/check-desktop.py` | PID and fallback fixtures passed. Live observation showed software, framebuffer stage 2, no installed plugin and no WindowServer NVDAccel2 client. The older core lacks the readiness property. |
| `bash package/stage.sh --require-firmware` then `--no-build --require-firmware` after fixing staged signatures | The first staging run found stale signature metadata on newly linked kexts during follow-up verification. The updated script signs the copies after bundling firmware. All 18 SHA-256 entries and five ad-hoc signatures passed. The staged bundle passed `nvd-metal-render --offline-iosurface` in the restricted sandbox. |
| `bash package/install.sh --dry-run --pkgroot "$pkg" --volume-root "$volume"` | Passed against a temporary empty directory and a second fixture containing a mock NVDAccel2 directory. Its backup was listed. Neither target changed. |
| `git diff --check` and `bash -n` on the edited scripts | Passed. |

All build products were kept under `$HOME/nvd-build`. The staged bundle
includes the later device texture work. The exact second GPU test build
was preserved separately under `desktop-live.Aag0Km`. The early firmware
variant is separate from both.

## Staged bundle recheck on 25G342

One additional approved `nvd-metal-render --accel2 "$bin"` run used the
staged plugin in `pkgroot-desktop.vYprYI` (executable SHA-256
`d3150f783146e717d6df0ab026f164090ec7364d87b55225116f47cb0720b152`).
All six checks printed PASS, including two changing surfaces, 28 strips,
120 green pixels and 583 preserved pixels. The zsh wrapper attempted to
assign the read-only variable `status` after the probe returned, so the
process exit code was not captured. The probe was not repeated.
`python3 tools/check-desktop.py` returned identical before and after
snapshots with WindowServer PID 201, software composition and no NVDAccel2
client belonging to WindowServer.

`bash tools/verify-all.sh` passed all 12 groups with the current sources.
`bash tools/build-kext.sh --early-firmware --verify` resolved 443/443 imports.
The staged package passed `shasum -a 256 -c SHA256SUMS` (18 files) and
`codesign --verify --deep --strict` (five bundles). `NVDMetalTest --offline`
and `--offline --queue-verify` passed with IOKit opens denied. All 32 mock
queues were released and all fills matched. The queue test now describes
buffer readbacks accurately in either mode. The staged shader-read texture
upload check only runs under `nvd-metal-render --offline-iosurface` and passed.
Logs are under `$HOME/nvd-build/desktop-recheck.tkb9RG`.

## Resource, map and pipe integration on 25G342

The build remains experimental. The single-display path checks the active
front-buffer address, stride, geometry and allocation length in NVDCore
under the modeset lock. The CPU performs the final copy. A stale or
different scanout is rejected. The current boot still uses the old driver.

| Command | Result |
| --- | --- |
| `bash tools/verify-all.sh` | 13 groups passed, zero failures and zero groups skipped. Includes 44 nv-xnu tests, 25 nv-display tests, 5 AIR tests and the IOAccel2 host tests. |
| `bash tools/test-accel2.sh` | Passed 60 simulated presentations, 64 framebuffer lifecycles, dual VBL delivery, map failure handling and compositor fixtures. All three C++ test binaries also passed with `-fsanitize=address,undefined -fno-sanitize-recover=all`. |
| `bash tools/build-accel2-kext.sh --verify` | 724/724 imports resolved. The linked resource, map, video memory and display pipe matched 79, 57, 69 and 306 slots respectively. |
| `bash tools/build-kext.sh --verify` and `bash tools/build-fb-kext.sh --verify` | 442/442 and 375/375 imports resolved. The separate `--early-firmware --verify` build passed 443/443 and verified 30,483,544 firmware bytes. |
| `PKGROOT="$out/pkgroot-final" bash package/stage.sh --no-build --require-firmware` | The normal builds from the verification run passed all 18 SHA-256 checks and five signature checks. The staged plugin passed sandboxed `nvd-metal-render --offline-iosurface`. |
| `bash package/install.sh --dry-run --volume-root "$out/empty" --pkgroot "$out/pkgroot-final"` | Passed. The empty APFS fixture remained empty. |
| `python3 tools/check-desktop.py` | WindowServer PID 201 reported software composition. No WindowServer NVDAccel2 clients, installed NVDMetal plugin or new display-pipe properties were observed. |

No new GPU run, installation, kernel collection update, boot setting change
or reboot was performed. Booting the matching components and verifying
WindowServer selection and sustained presentation remain pending.

## Type 8 IOSurface imports and isolated link, 2026-12-12

Results under `$HOME/nvd-build/desktop-import.31PSqm` supersede the earlier
staging notes. See [import constraints](IOACCEL2-IMPORT.md) and the
[package variants](../package/README.md).

- `bash tools/verify-all.sh` passed all 13 groups including 46 nv-xnu tests.
  `bash tools/test-accel2.sh` subsequently passed with the added 116 import
  cases. Final static builds resolved 441/441 normal Core imports, 442/442
  early Core imports and 742/742 NVDAccel2 imports.
- One approved `nvd-metal-render --accel2` run on the older loaded driver
  passed seven checks. The probe reported zero clear timeouts, 205 blended
  pixels, two changing sources with 28 clipped strips, and 120 green plus
  583 preserved pixels for the offset viewport. It explicitly reported
  `LIVE staged fallback` for the sampler. The executable SHA-256 in both
  staged Metal bundles matches the tested binary
  `91b797038edb3cfebc9ae773d31ad8e0a32bb616875884eff2fb570088135a8c`.
- `python3 tools/check-desktop.py` returned identical before and after reports.
  WindowServer PID 201 used software composition with no NVDAccel2 clients
  or installed NVDMetal bundle. The existing driver lacks the new properties.
- Both `package/stage.sh --no-build` variants passed 18 hash and five signature
  checks. `python3 -B package/test_deploy.py -v` passed eight tests and
  `bash package/test_stage.sh` passed including four negative cases.
  Both installation previews left the APFS fixture empty.
- An initial test collection omitted the project kexts despite a successful
  kmutil exit. The log identified invalid ownership. After the user made the
  three test copies root:wheel, `kmutil create -n aux -x` with the explicit
  staged paths and Apple's 25G342 BootKC and SystemKC linked `kc-test/Owned.kc`.
  `python3 -B tools/verify-desktop-kc.py "$out/kc-test/Owned.kc" "$out/early/pkgroot"`
  passed for that output directory. All three UUIDs matched and the full
  30,483,544-byte firmware image appeared once in NVDCore. The verifier
  rejected the incomplete collection and a mismatched normal package.

This is a three-kext link test only. Do not replace the live AuxKC with it.
It omits other boot extensions. A live test requires a recoverable installation
that preserves existing extensions, the matching plugin and kexts, and a
separately approved boot. No system installation, active collection update,
boot setting change or reboot was performed.

## Approved installation on 25G342, before reboot

A subsequent approval covered the three NVD kexts, NVDMetal and a conditional
system AuxKC replacement. The isolated three-entry collection was never
installed. A separate eight-entry preflight preserved all five unaffected
entries. The final candidate was built from installed paths with
`kmutil create -n aux -x` and explicit bundle paths from the original index.
Its identifier, version, path and UUID tuples were checked before replacement.
NVDAccel, AppleMobileDevice, RemoteVirtualInterface, HighPointRR and
HighPointIOP remained unchanged, including AppleMobileDevice's empty UUID.

`kmutil inspect -A /Library/KernelCollections/AuxiliaryKernelExtensions.kc --show-kext-uuids -V release --no-variant-extension`
and `xcrun dwarfdump --uuid` agreed after installation.

| Installed kext | UUID expected after boot |
| --- | --- |
| NVDCore | D5BA9741-EBC3-302F-8336-1477A2C9D94B |
| NVDFramebuffer | 8FD4648C-2C64-3BAD-88DD-F870E72604F4 |
| NVDAccel2 | 37246A9B-C4D8-319B-BBBD-A77E7DF19C92 |

`codesign --verify --deep --strict` and `diff -qr` passed for all four
bundles against the early package. The installed collection retained the
original owner, permissions and file flags. It contains the 30,483,544-byte
TU10x image once. The final SHA-256 is
`42348be9465e057b6bfd333be1fc2d3679efb5ad89fbd9fde7c8e529118a84d0`.
Local evidence is in `$HOME/nvd-build/desktop-import.31PSqm/installed-verified.log`.

The private backup is `/private/var/backups/nvdriver-desktop-3m6g0rsk`.
Its `before/Library/Extensions` contains the original three kexts.
`before/Library/KernelCollections/AuxiliaryKernelExtensions.kc` holds the
verified original collection with SHA-256
`8e82accb213328e46b9799e78042afa4d4285e1ef8c8742adb1c520e2aa5d195`.
The plugin was absent. The snapshot and record JSON files describe the
preimage and expected installation. A complete recovery must restore the
old collection along with the old bundles and remove the newly added plugin.
The generic file-only restore does not restore a kernel collection.

`python3 tools/check-desktop.py` saw the installed plugin, the same
WindowServer PID 201 and software composition. The current boot has
`nvdbringup=9 nvddisp=1 nvdfb=1 nvdaccel2=1 nvdmetal2=1 nvdqueueprobe=1`.
It lacks the separate `nvddisplaypipe=1` opt-in. No boot settings were
changed, no kext was loaded or unloaded and no reboot was performed.
Verification after boot must distinguish the new UUIDs, readiness, direct
sampling, WindowServer Metal selection and actual presentation.

## Recovery after the 16:55 boot on 25G342

`kmutil showloaded` confirmed all three new UUIDs. The NVDCore boot log
showed GSP ready at 16:55:32.837. BAR1 probe VA 0x31a0000 returned
0xbad0ac40 and reverse read 0. Root rollback succeeded, but the screen
remained on verbose text. WindowServer activated software at 16:55:35.590.
`python3 tools/check-desktop.py` showed Stage 1 without an active scanout.

The recovery build defers both automatic GSP paths on level 9 display
boots. The firmware upload job was already disabled. The explicit loader
remains available for separate testing. An embedded build now additionally
requires nvdearlyfw=1 to attempt the failed early path. The forward probe
must match before a reverse BAR1 write. This avoids the failing transition
during boot. The cause of the BAR1 mismatch is still unknown.

`cargo test --manifest-path kernel/nv-xnu/Cargo.toml` passed 46 tests,
including the recorded value, no reverse write and root rollback.
`bash tools/build-kext.sh --with-firmware --verify` resolved 441/441 symbols.
`bash package/stage.sh --no-build --require-firmware` verified 18 files.
Expected recovery Core UUID is EE0DC49A-5DD5-366C-A118-B89F8894B50C.

Installed only the recovery Core. The backup of the preceding early build
is /private/var/backups/nvdriver-defer-lc_4yaqy. The replacement AuxKC
SHA-256 is f651224048a31b6cde5a6350ac1fb06eb10ad1353dbaca9286e0b6a7d04d6ed4.
All seven other entries were preserved. The restart was scheduled with
`shutdown -r +1`. Visible desktop recovery awaits postboot observation.

## Recovery boot verified, 17:06:18 +0700

The user confirmed the screen was visible again. `kmutil showloaded` matched
the recovery Core UUID and the unchanged Framebuffer and Accel2 UUIDs.
The kernel log showed Stage 1 GOP 1920x1080 with stride 8192 and explicit
firmware deferral. `python3 -B tools/check-desktop.py` confirmed
`firmware_deferred=true`, the installed but unadvertised plugin and software
composition at 17:06:36. No WindowServer NVDAccel2 client was observed.
`nvd-fwload --level 9 --dry-run` passed with IOKit opens denied.
Stage 2 and Metal remain unverified on this boot.

## Late firmware on recovery boot, 17:19:44 +0700

One approved `sudo /usr/local/bin/nvd-fwload --level 9` upload completed
with 30,483,544 bytes in 30 chunks. The NVDCore IORegistry diagnostics
confirmed a 64 MiB BAR1 identity mapping with both markers
0x6a102b1a/0x51de0ba1. DpB reached Stage 2, 1920x1080 at 60 Hz, stride 8192.
Repeated `python3 -B tools/check-desktop.py` reports showed NVDMetalReady
and plugin advertisement. WindowServer PID 201 retained software composition,
with no NVDAccel2 clients and display pipe disabled. No render probe was run.
This late success does not establish the cause of early BAR1 failure.
Evidence is under `$HOME/nvd-build/desktop-late.ogaKrT` in current-boot.log,
display.log, before.json and final.json.

## Direct sampler probe after late firmware, 2026-12-12

[Live queue result](IOACCEL2-IMPORT.md#direct-sampling-on-the-recovery-boot-2026-12-12)
passed on NVDCore EE0DC49A-5DD5-366C-A118-B89F8894B50C with the installed
plugin. `python3 -B tools/check-desktop.py` matched before, after and on
recheck. The 1920x1080 60 Hz scanout remained at Stage 2. WindowServer
PID 201 still reported software composition. The running kernel lacks
`nvddisplaypipe=1`, so NVDAccel2::refreshMetal leaves display registration
off even after Metal readiness. This does not establish the cause of
SkyLight's compositor choice. The direct source test does not exercise
the family's display transactions or the CPU copy into the scanout.

## Geekbench 7 discovery, 2026-12-12

Five geekbench_avx2 reports at 17:27–17:29 show the same exception path.
`log show --last boot --predicate 'process == "geekbench_avx2" AND eventMessage CONTAINS "unrecognized selector"'`
identifies missing `-[NVDMTLDevice maxTransferRate]` in all five. Geekbench
had an NVDAccel2 queue. The Metal SDK declares a uint64_t host-to-VRAM
transfer ceiling. The plugin now reads PCIe registry link capabilities
and negotiated width. The measured GPU and bridge advertise Gen3 x16,
giving a theoretical 15,753,846,153 bytes/s after line encoding.

`bash tools/build-metal.sh` and signature verification passed. Sandboxed
`nvd-metal-test` passed selector and link bounds tests. Sandboxed
`nvd-metal-render --offline-iosurface` passed. The actual benchmark
has not been rerun. Additional unsupported Metal features may still matter.

Installed the signed plugin with executable SHA-256
`c2748f812ede0b6e9a32e969f4bf19ad9556061754ce623a1dbdc2b67209c1d1`.
The previous plugin and boot-args.plist are in
`/private/var/backups/nvdriver-displaypipe-i7qkcfmp`. The NVRAM readback
matched the old string with only ` nvddisplaypipe=1` appended. AuxKC unchanged.
Manual firmware staging remains in effect. Restart scheduled with
`shutdown -r +1`. Check the actual boot flags before staging firmware.

## Display Pipe enabled, 2026-12-12

After the 17:38 reboot with nvddisplaypipe=1, SkyLight activated software
composition at 17:38:33. GPUWrangler registered both NVD services. Manual
`nvd-fwload --level 9` completed at 17:42. `python3 -B tools/check-desktop.py`
showed Stage 2, 1920x1080 at 60 Hz, stride 8192 and Display Pipe enabled
and ready. WindowServer PID 201 still had no pipe or NVD queue client and
no copied frame sample. Desktop acceleration remains unverified.

The 17:43:14 and 17:44:54 geekbench_avx2 exception logs now show MPSCore
calling the missing `-[NVDMTLDevice newHeapWithDescriptor:]` during
initialization. Neither run produced a benchmark result.

## Metal heaps and MPS compatibility, 2026-12-12

The heap implementation now handles automatic and private heaps, shared and
private buffer placement, private texture aliasing and the public
`heapBufferSizeAndAlignWithLength:options:` query. Unsupported resource
options, tracked hazards, managed or memoryless storage, invalid alignments,
zero-sized requests and oversized allocations are rejected before an RM
allocation. Private heap readback uses the existing mock command queue path.

The offline test also initializes MPS matrix multiplication and Gaussian blur
objects through `MPSSupportsMTLDevice` on the mock device. It passed automatic
and placement heap metadata, aliasing, private-heap blit readback and the MPS
initialization path without opening the GPU. The test binary was linked with
the public MetalPerformanceShaders framework. The updated bundle was signed
and installed only as the userspace plugin after preserving the prior bundle
at `/private/var/backups/nvdriver-heap-bcqhpg_z/NVDMetal.bundle`.

The installed executable SHA-256 is
`de59e042407fb40a180511b87b02ed20396dba7994e4029e7a7c803193c2df53`.
`codesign --verify --deep --strict` passed for the installed bundle. No kext,
AuxKC, boot argument, NVRAM value or loaded service was changed for this
heap update. Geekbench has not yet been rerun after installation, so its
compatibility is still unverified.
