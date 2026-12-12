# M5e: native Metal compute queue validation

2026-12-10. Display remains at the user's accepted temporary state. This pass
changes userspace Metal/RM code and offline tooling; no running kext, firmware,
installed bundle or boot configuration was changed.

## Queue and completion changes

- Both live and mock queues require the TSG schedule control (`0xa06c0101`,
  three bytes) and work-submit-token query (`0xc36f0108`, four bytes).
  Sources: `core/nv-core/src/rmapi/channel.rs::{schedule,work_submit_token}`;
  `reference/nvdriver/tools/check_rmapi_channel_binary.py`.
  A failed query aborts creation before PUT; channel ID is never substituted.
  Mock tokens deliberately differ from channel IDs, using synthetic values
  that are never used by the live transport.
- A mapped usermode doorbell is required. The init packet is published and
  USERD GPGET must catch up before returning the queue. Full CPU fences order
  cached queue data and WC shader uploads before MMIO. USERD/doorbell layout
  source: `core/nv-core/src/fifo.rs`; the class-specific register mapping is
  described in `core/nv-core/src/rmapi/memory.rs`.
- Submission waits use a two-second monotonic deadline. An unfinished fence
  produces `MTLCommandBufferErrorDomain / MTLCommandBufferErrorTimeout`,
  retires the TSG and rejects further submissions to that queue. Completion
  statistics advance only after the fence completes. If RM refuses TSG
  release, the backend retains its connection and mappings for process
  lifetime rather than unmapping possible live DMA. This fallback is not a
  GPU reset or a guarantee of recovery after process termination.
- A complete command batch is validated before publication or mock copy/fill.
  Checks include overflow-safe buffer ranges, required compute bindings,
  threadgroup sizes, 64 KiB shared-memory bounds and at most 16 dispatches per
  batch. Live shaders require AIR compilation; placeholder IR is rejected.
  Recommitting a submitted command buffer does not submit it again.
- Partial threadgroups requested through `dispatchThreads` are rejected until
  edge-thread masking is implemented. Rounding them up could access beyond
  the caller's buffers. Aligned dispatches remain supported.

## Compute probe

`tools/build-metal.sh` also builds `$HOME/nvd-build/nvd-metal-compute` from
`userspace/metal/NVDMetal/test/nvd_metal_compute.m`. It loads only our bundle
and directly instantiates our device, without enumerating other GPU plugins.

The required first argument is `--offline` or `--live`; no mode is implicit.
Offline mode checks MSL→AIR→NIR→NAK compilation, dispatch encoding and mock
copy/fill, and explicitly reports that GPU arithmetic was not tested.

After explicit user approval under [AGENTS.md §2](../AGENTS.md), the coordinator
can run the probe against the already running NVDCore session:

```sh
"$HOME/nvd-build/nvd-metal-compute" --live \
  "$HOME/nvd-build/NVDMetal.bundle/Contents/MacOS/NVDMetal"
```

Live mode initializes output to NaNs, dispatches 256 vector additions through
the native Metal API and compares every result against the CPU calculation.
A separate completed command buffer verifies copy/fill readback. It returns
failure on initialization, compilation, queue, timeout or numerical errors.
The probe itself loads the build directly, but successful physical compute also
requires a kernel implementation of GPU VASpace, memory mappings and channels.
The installed NVDCore does not yet provide those operations; see the observed
initialization failure below. A userspace bundle update alone is insufficient.

## Verification

| Command | Result |
| --- | --- |
| `CARGO_TARGET_DIR="$HOME/nvd-build/rmapi" "$HOME/.cargo/bin/cargo" test --manifest-path userspace/rmapi/Cargo.toml` | 5 librmapi and 4 uAPI tests passed; includes control sizes/routing, distinct mock token and one-shot C ABI failure injection. |
| `CARGO_TARGET_DIR="$HOME/nvd-build/nvd-smi" "$HOME/.cargo/bin/cargo" test --manifest-path userspace/tools/nvd-smi/Cargo.toml` | 4 passed. |
| `bash tools/build-metal.sh` | Built bundle and both probes; ad-hoc signature verified. |
| `sandbox-exec -p '(version 1) (allow default) (deny iokit-open)' "$HOME/nvd-build/nvd-metal-test" "$HOME/nvd-build/NVDMetal.bundle/Contents/MacOS/NVDMetal"` | All 9 phases passed; queue regression covers schedule/token failures before doorbell, invalid batches, 1,100 repeated dispatches across ring wrap, actual bounded timeout, completion handler/error, and refusal of subsequent work. |
| `sandbox-exec -p '(version 1) (allow default) (deny iokit-open)' "$HOME/nvd-build/nvd-metal-compute" --offline "$HOME/nvd-build/NVDMetal.bundle/Contents/MacOS/NVDMetal"` | Passed; 2 completed mock submissions, token `0x5a0001`, zero timeouts. |
| `bash -n tools/build-metal.sh tools/verify-all.sh` | Passed. |
| `git diff --check` | Passed. |

The unified verifier now includes the offline compute probe and preserves
failure status from each Metal build/test step.

## Remaining work

Physical compute execution, cache visibility, queue initialization and the
timeout/teardown behavior on TU106 remain unverified. Commit remains
synchronous. Rendering, IOSurface sharing, block-linear texture transfers,
desktop compositing and full system Metal discovery are separate unfinished
work; this milestone does not establish desktop Metal acceleration.

## First live initialization attempt

The user ran `nvd-metal-compute --live` and received the generic device-init
failure. After adding per-thread creation diagnostics, rerunning the same
command against the loaded NVDCore returned exit 1 with:

```text
FAIL: NVDMetal device initialization: allocate VASpace (0x90f1): kernel GPU VM bridge required failed: status=0x00000056 (NV_ERR_NOT_SUPPORTED)
```

No queue was created and no compute/copy work was submitted. The kernel's
`rm_dispatch::Client::allocate` deliberately rejects `CLASS_VASPACE_FERMI`,
VRAM/virtual-memory objects, usermode doorbells, TSG and GPU channel classes.
`Client::check_dma` also returns `NOT_SUPPORTED`. Current root/device/subdevice
objects are host bookkeeping; `FirmwareControl` only supports telemetry
controls using the internal GSP handles. The generous RM mock does not model
these kernel limitations. The earlier inference that offline queue success
made the installed kernel ready for a live compute probe was incorrect.

Creation errors now identify version negotiation, root, device, subdevice,
VASpace, or usermode allocation/mapping and include the returned status.
The sandboxed Metal suite injects unsupported-class failures for all five
object creation stages and verifies their diagnostic text. RM/uAPI tests
remain 5+4 passed; the bundle builds/signs and the offline compute probe passes.

Before a functional kernel update can be staged, implement and test:

1. GSP object ownership per user client, including mirrored root/device handles,
   explicit free and client-close cleanup. Reference:
   `reference/nvdriver/src/nvidia/kernel/gsp_route.rs::{post_alloc,free_client}`.
2. A common VRAM reservation policy excluding GOP, display scanout/instance
   blocks, BAR1 page tables and GSP reservations. User-client pageable memory
   must also gain wired DMA backing before GPU mapping.
3. Kernel-owned MMU v2 VASpace roots, server-reserved PDE setup and TLB
   invalidation, followed by real system/VRAM mappings and retirement.
   Reference: `ga10x_mem.rs::vas_server_pdes`,
   `ga10x_objects.rs::vas_kernel_side` and upstream
   `core/nv-core/src/mmu/v2_map.rs`. Forwarding `RmAlloc(0x90f1)` alone would
   omit the host page-table setup and is insufficient.
4. Doorbell mapping, channel/context resources and scheduling/token controls,
   with teardown confirmed before releasing backing pages.

Reinstalling the current build does not supply this missing kernel bridge.
No kernel implementation or installation was performed during this diagnosis.

The subsequent kernel VASpace/memory implementation, staged package and
memory-only hardware gate are documented in
[M5f](M5F-KERNEL-GPU-BRIDGE.md). Channel/GR setup and physical compute remain
unfinished.
