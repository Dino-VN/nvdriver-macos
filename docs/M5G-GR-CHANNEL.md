# M5g: TU106 GR and compute channels (live probe passed)

M5f's memory-only probe passed on hardware. This change implements the next
kernel layer in `kernel/nv-xnu/src/gpu_engine.rs`, reached through the existing
per-client RM bridge. The corrected build is installed and active; its live
compute probe passed on the GPU as recorded below.

- TSG creation queries the method-buffer size and promotes two prepared
  system-memory buffers using the R580 `0xa06c010a` payload.
- Channel creation validates the GPFIFO mapping and requires VRAM USERD.
  Kernel-owned instance/RAMFC, USERD and method-buffer descriptors use upstream
  `CHANNEL_ALLOC_580`; userspace cannot supply kernel descriptors or privileged
  flags. USERD now has a separate CPU-visible VRAM allocation in NVDMetal.
- GR sizes, alignments, subcontext headers and runlist IDs come from GSP
  controls. A private privileged channel captures the golden 3D context before
  the first client compute object. Per-group contexts and global buffers are
  mapped in the reserved 960..1020 GiB range, with PTE privilege and read-only
  protections applied before publication. All private VRAM is zeroed before use.
- Schedule is forwarded only for an initialized group. Work-submit tokens use
  the queried GR0 runlist and allocated CID; missing runlist data returns failure.
- Ring and USERD handles remain pinned through uncertain channel constructors.
  Group FREE retires channel references; private GR backing and mappings remain
  retained until confirmed root FREE. Failed root FREE stops new publication.

Sources: allowed `reference/nvdriver/src/nvidia/kernel/ga10x_objects.rs`
(`tsg_alloc`, `channel_alloc`, `golden_run`, `gr_object_alloc`,
`work_submit_token`), `ga10x.rs` (`gr_buffer_info`, `device_info`),
`ga10x_mem.rs` (`alloc`, `fill`, `map4k_flags`), and upstream
`core/nv-core/src/gpu/gsp_gmc.rs::rm_layout`. No `core/` edits.

The original path supported four groups and GR0 channels with no context-share,
CC tail or notifier. Internal buffers use a separate heap carved from the top
of the CPU-RM VRAM heap before display starts; CPU-visible memory keeps the
M5f low heap. Retaining group context allocations until root FREE bounds reuse;
long-lived clients creating many queues can exhaust the reserved heap.
The original shared DMA pool was bounded to 24 slots to avoid a large stack frame
during initialization. Static frame measurements are not a full runtime
kernel-stack proof.

## Verification

| Command | Result |
| --- | --- |
| `CARGO_TARGET_DIR="$HOME/nvd-build/nv-xnu-host" "$HOME/.cargo/bin/cargo" test --manifest-path kernel/nv-xnu/Cargo.toml` | 35 passed, including golden ordering, R580 descriptors, real runlist token, protected PTEs, rejection of untrusted fields and retention after failed promotion/root teardown. |
| `CARGO_TARGET_DIR="$HOME/nvd-build/rmapi" "$HOME/.cargo/bin/cargo" test --manifest-path userspace/rmapi/Cargo.toml` | 5 librmapi and 4 uAPI tests passed. Mock now rejects sysmem USERD when backing is supplied. |
| `bash tools/build-kext.sh --verify --with-firmware` | Built; 438/438 symbols resolved; no SIMD/MMX/red-zone findings. Existing nightly core future-compatibility warning remains. |
| `bash tools/build-metal.sh` | Built and signed the bundle and both probes. |
| `sandbox-exec -p '(version 1) (allow default) (deny iokit-open)' "$HOME/nvd-build/nvd-metal-test" "$HOME/nvd-build/NVDMetal.bundle/Contents/MacOS/NVDMetal"` | All 9 phases passed, including 1,100 mock submissions and queue failure/timeout cases with separate VRAM USERD. |
| `sandbox-exec -p '(version 1) (allow default) (deny iokit-open)' "$HOME/nvd-build/nvd-metal-compute" --offline "$HOME/nvd-build/NVDMetal.bundle/Contents/MacOS/NVDMetal"` | 2 mock submissions completed; GPU arithmetic not tested. |

Staged with `PKGROOT="$HOME/nvd-build/pkgroot-gr-channel" bash package/stage.sh
--no-build --require-firmware`: 12 files, manifest and signature verified.
NVDCore UUID: `3ACCD692-F360-372D-A589-C99C681FC00D`.

Installation/AuxKC rebuild requires approval under AGENTS.md section 2.
After installing and rebooting, confirm this UUID is loaded, start firmware
level 9, then run memory-only first and full live compute only with approval:

```sh
"$HOME/nvd-build/nvd-metal-compute" --memory-only \
  "$HOME/nvd-build/pkgroot-gr-channel/Library/GPUBundles/NVDMetal.bundle/Contents/MacOS/NVDMetal"
"$HOME/nvd-build/nvd-metal-compute" --live \
  "$HOME/nvd-build/pkgroot-gr-channel/Library/GPUBundles/NVDMetal.bundle/Contents/MacOS/NVDMetal"
```

The live probe must verify all 256 vector-add results and copy/fill output.
An offline pass does not establish working GR firmware activation, cache
visibility or GPU arithmetic. Rendering, desktop Metal discovery and app
acceleration remain separate unfinished work.

## Approved installation

The user approved installing this package, rebuilding AuxKC and testing after
their reboot. On 2026-12-10 at 20:08, the fixed-scope coordinator script
`/tmp/nvd-gr-install.sh` replaced only the staged NVD artifacts and ran the
explicit three-kext `kmutil create` command from `package/install.sh`. It
exited 0; no broad third-party Info.plist scan, unload or reboot was performed.
Existing NVD artifacts were backed up at
`/var/backups/nvdriver-macos-20261210-200857`.

`shasum -a 256 -c /Users/dino/nvd-build/pkgroot-gr-channel/SHA256SUMS` from `/`
verified all 12 installed files. `kmutil inspect --no-variant-extension -A
/Library/KernelCollections/AuxiliaryKernelExtensions.kc --show-kext-uuids
--show-extension-info` confirmed NVDCore UUID
`3ACCD692-F360-372D-A589-C99C681FC00D` in the rebuilt AuxKC.
`kmutil showloaded -b org.nvdriver.NVDCore` still reported M5f UUID
`59A7CBF2-6A6A-342E-A1A4-5F2156B2E55F`; reboot is required before the approved
firmware startup, memory-only test and live compute probe.

## First live channel attempt and correction

After reboot, `kmutil showloaded -b org.nvdriver.NVDCore` confirmed UUID
`3ACCD692-F360-372D-A589-C99C681FC00D`. Firmware level 9 started; telemetry
reported 6,144 MiB VRAM. The memory-only command exited 0 and passed shader
readback and five buffer mappings. The full live command then exited 1:

```text
FAIL: queue initialization: allocate Turing channel (0xc46f) failed: status=0x0000001f
```

No command queue was returned and no compute work was submitted. Telemetry
remained available afterward. GR promotion/golden capture was not reached.

`core/nv-core/src/rmapi/channel.rs::channel_alloc` explicitly rejects a
nonzero `hVASpace` on a group-parented channel. The UMD had supplied the TSG's
VASpace again, and the new host validation had incorrectly required that
value. Both now require zero and inherit the group's VASpace for validation
and GR mappings. The mock enforces the same parent rule, with an explicit
rejection regression. Hardware confirmation of this correction is pending.

Channel `processID` also now comes from Apple's public `proc_selfpid()` KPI,
matching the reference's calling-process PID instead of reusing a private-root
sentinel. The declared BSD KPI dependency was added after `kmutil libraries`
identified it. GSP allocation rejections now log class, handles, payload size
and status to distinguish firmware refusals from host validation.

Reverification passed: 35 kernel tests; 5 librmapi + 4 uAPI tests; all 9
sandboxed Metal phases; offline compute; static kext checks with 439/439
symbols and no SIMD/MMX/red-zone findings. Logs are saved under
`/Users/dino/nvd-build/gr-channel-fix-checks/`.

The corrected package replaced the staged `pkgroot-gr-channel`. Installation
via `/Users/dino/nvd-build/install-gr-channel.sh` at 20:34 exited 0, validating
all 12 staged and installed files and rebuilding AuxKC. The script checks only
the explicit NVD artifacts. Backup, including the previous AuxKC:
`/var/backups/nvdriver-macos-20261210-203441`.
Installed NVDCore and rebuilt AuxKC contain UUID
`1679B255-CB3D-3902-9DC7-0D32EC8ABCC2`; after the user's reboot,
`kmutil showloaded -b org.nvdriver.NVDCore` confirmed that UUID is active.

## Corrected live verification

After the second reboot, `sudo /usr/local/bin/nvd-fwload --level 9` staged
30,483,544 bytes in 30 chunks and GSP-RM reported 6,144 MiB VRAM. The
memory-only probe again passed:

```text
PASS: live VASpace, shader upload/readback and 5 shared buffer mappings; compute NOT submitted
```

The full live probe then exited 0:

```text
Mode: LIVE GPU; device: NVIDIA GeForce RTX 2060 (RMAPI)
Completed: 2 submissions; token=0x8; timeouts=0
PASS: 256 GPU vector sums and copy/fill readbacks verified
```

This confirms the corrected TSG VASpace inheritance, channel allocation,
golden/GR setup, scheduling/token path and actual TU106 compute arithmetic for
the probe workload. It does not establish full Metal app integration,
rendering, textures, IOSurface sharing or desktop compositor acceleration.

## Sequential queue DMA lifetime (2026-12-11)

The ARC-enabled app probe now provides `--queue-verify`. It creates 32 queues
on one device, submits a different GPU fill on each, checks all 256 readback
bytes and verifies each queue's weak reference clears after its autorelease
pool drains. On the preceding running kernel it failed at iteration 6 with
`allocate/promote TSG method buffers (0xa06c): status=0x1a`, despite successful
Objective-C queue retirement in the first five iterations.

Successful TSG FREE now returns that group's two system method buffers to
the coherent DMA allocator. They have no host context PTEs and no remaining
channel references after GSP confirms teardown. Private GR context backing
and mappings remain retained until root FREE. Failed GSP FREE retains the
group and all DMA; failed DMA release preserves ownership and poisons new
publication until root cleanup. Context VRAM/VA retention remains a separate
limit for long-running clients.

Verification:

- `CARGO_TARGET_DIR="$HOME/nvd-build/nv-xnu-tests" "$HOME/.cargo/bin/cargo" test --manifest-path kernel/nv-xnu/Cargo.toml`:
  37 passed. Includes 64 sequential TSG/channel lifetimes with four system-DMA
  slots, failed GSP FREE and failed DMA release.
- `bash tools/build-kext.sh --verify`: passed, 439/439 symbols resolved and
  no SIMD/MMX/red-zone findings.
- `bash tools/build-accel2-kext.sh --verify`: passed; no new display behavior
  enabled.
- `bash tools/build-metal-test-app.sh`: built and signed.
- App `--system --verify`: seven GPU/API checks passed; depth, MSAA and
  multiple targets remain unsupported.

Installed NVDCore UUID `22179A04-E277-36EB-B790-E895E2006DF0`, with the
preceding kext and AuxKC backed up in
`/var/backups/nvdriver-core-queue-lifetime.bP9z0Tsl`. AuxKC comparison preserved
all other extension entries. The user authorized an immediate reboot.
The new queue-lifetime behavior still requires live verification afterward:

```sh
"$HOME/nvd-build/NVDMetal GPU Test.app/Contents/MacOS/NVDMetalTest" --system --queue-verify
"$HOME/nvd-build/NVDMetal GPU Test.app/Contents/MacOS/NVDMetalTest" --system --verify
```

Full WindowServer GPU compositing is not working yet. Framebuffer resource,
GPU mapping and display transaction integration remain pending.


## Desktop queue capacity (2026-12-13, offline)

Removed the four-TSG and 32-channel cutoffs. User ChIDs remain 8 through
4095. The 12-bit token encoding in `ga10x_objects.rs::work_submit_token`
does not guarantee firmware capacity. That reference uses a smaller 2048-ID
allocator. GSP errors still propagate. Failed constructors retain ownership
until confirmed teardown.

The 24-slot DMA manager now serves boot only. Each engine buffer owns a
zeroed contiguous XNU descriptor checked for page alignment, segment length
and 40-bit reachability. Uncertain shutdown quarantines these descriptors.
An enlarged inline manager overflowed the host test stack during development.

Removed the 256-entry limits for connection objects, promoted roots, CPU/GPU
mappings and events. Generated handles use the nv-core server ranges. The
2 GiB per-connection system memory budget and 64 MiB per IOAccel import
remain. No shared client count limit was found in NVDCore or NVDAccel2.

The low heap uses half the smaller of the usable BAR1 aperture (less two
probe pages) and the CPU-RM range after excluding GOP and the reported
console. This gives 120 MiB minus one page for a 256 MiB BAR1 and a 16 MiB
reservation, up from 16 MiB. Local allocations can use the available heap
without the former 64 MiB cutoff. Half the remaining CPU-RM range goes to
engine VRAM (formerly capped at 256 MiB), leaving the middle for display.

For one NVDMetal queue per client, `nvd_rmapi_backend.c::rmapi_queue_create`
uses a 1 MiB system ring and a 4 KiB VRAM USERD. Turing class 0xc46f adds
4 KiB instance/RAMFC VRAM. Two page-rounded method buffers use at most
512 KiB DMA per group. The Turing fixture in
`ga10x_objects.rs::ctx_sizes_for_family` gives 1,620 KiB private GR VRAM
per TSG. At 64 queues that totals 101.75 MiB VRAM and at most 96 MiB
system memory before page tables, shared GR/FECS, golden setup, firmware
and app allocations. Actual sizes come from GSP. The driver logs the GR
sizes once. Live TU106 sizes and desktop stability remain unverified.

- `cargo test --manifest-path kernel/nv-xnu/Cargo.toml` passed 55 tests,
  including 129 scheduled mock clients, ChID exhaustion/reuse, 258 separate
  DMA descriptors, failed shutdown, a 4K console and 300 CPU mappings.
- `bash tools/build-kext.sh --early-firmware --verify` passed (443/443 symbols).
- `bash tools/build-kext.sh --verify` passed (441/441 symbols).
- `git diff --check -- kernel/` passed.
