# M5h: native Metal rendering bring-up

Userspace changes are built under `$HOME/nvd-build`; they are not installed.
The loaded M5g kernel is unchanged. WindowServer acceleration is unfinished:
IOAccel2 resource/map/queue/surface integration and presentation are still needed.

## Verified baseline (2026-12-10)

- `bash tools/build-metal.sh`: bundle and rendering probes built and signed.
- `nvd-metal-render --live NVDMetal.bundle/Contents/MacOS/NVDMetal`: passed
  actual C597 RGBA/BGRA linear-target clears, pixel readback, row padding,
  allocation guards and atomic rejection of draws without a pipeline;
  two submissions, zero timeouts. The first clear attempt wrote no pixels;
  explicitly enabling rendering and setting surface clip, as in Mesa, fixed it.
- `nvd-metal-graphics-compiler NVDMetal.bundle/Contents/MacOS/NVDMetal`:
  vertex and fragment AIR compiled through NIR/NAK into SM75 SASS and SPHv4
  headers; mismatched stages rejected. This is compiler verification only.
- `nvd-metal-triangle --offline NVDMetal.bundle/Contents/MacOS/NVDMetal`:
  shader compilation and C597 stage/draw encoding passed. RM mock does not
  rasterize triangles and this result does not prove working graphics.
- The first `nvd-metal-triangle --live ...` timed out waiting for completion;
  its TSG was retired. Telemetry remained available afterward. No kernel
  unload, reset or reboot was performed. The correction and successful live
  rasterization are recorded below.

All commands above use executables and the bundle from `$HOME/nvd-build`.
Offline probes use `sandbox-exec -p '(version 1) (allow default)
(deny iokit-open)'` to prevent hardware access.

## Implementation and references

The narrow Metal path supports shared buffer-backed, single-sample 2D
RGBA8/BGRA8 targets with 128-byte-aligned base/pitch, clear/store passes,
float4 position-only vertex output and color-0-only fragment output.
The blend path supports premultiplied source-over. Texture sampling,
depth/stencil and stage-in attributes remain pending.
Unsupported encoder operations must fail before submission.

Method definitions come directly from Mesa's
`src/nouveau/headers/nvidia/classes/clc597.h`. State and shader upload layout
are based on `src/nouveau/vulkan/nvk_cmd_draw.c`, `nvk_cmd_clear.c` and
`nvk_shader.c`. AIR is parsed by this project's Rust parser, then translated
to Mesa NIR and compiled by NAK; no Apple implementation is copied.

## Triangle timeout isolated and fixed

After the user's reboot at 22:01, NVDCore UUID
`1679B255-CB3D-3902-9DC7-0D32EC8ABCC2` was still active. Level-9 firmware was
started under the existing approval; the memory-only probe passed again.
Offline Metal's nine phases passed, including 1,100 RM mock submissions;
five AIR Rust tests and formatting of changed AIR files passed.

Host WFI semaphore checkpoints isolated the stall to the method
`SET_ANTI_ALIAS_RASTER`: completion immediately before it succeeded, while
completion immediately after it never arrived. The non-privileged TU106
channel stalled even with the 1X1 value. Mesa NVK's
`nvk_cmd_set_sample_layout` uses `SET_ANTI_ALIAS` instead. Removing the
redundant raster method fixed the probe. The draw emitter also now explicitly
sets topology, shader/AAM version checks, SM75 pixel-shader watermarks,
single-pass sample state, sample masks, user clip and layer state from Mesa.

`$HOME/nvd-build/nvd-metal-triangle --live
$HOME/nvd-build/NVDMetal.bundle/Contents/MacOS/NVDMetal` exited 0:

```text
PASS: LIVE GPU vertex/fragment triangle: red=1152 background=2944, guards intact
```

The probe compiles MSL using Metal's compiler, translates AIR through this
project's NIR/NAK bridge, uploads SPH/SASS and vertex data, submits C597 drawing,
and validates every output pixel and allocation guards. This proves the narrow
native vertex/fragment render path, not WindowServer acceleration. Live clear
also passed again after the timed-out queues; telemetry remained available.

## Fragment buffer reads and two draws

The first buffer-backed fragment shader drew white pixels along the triangle
edge. The same probe passed with NAK's `nougpr` debug option. NVDMetal now
initializes fragment helper loads once per graphics queue using the fixed
Turing MME transaction from Mesa's `nvk_cmd_draw.c`. The macro uses Mesa's
builder, requests the documented mask/value for this context and waits for
the firmware acknowledgment. The offline triangle probe runs the macro
through Mesa's MME simulator before checking its command stream.

`bash tools/build-metal.sh` built and signed the bundle. With
`NAK_DEBUG` unset, `nvd-metal-triangle --live` passed both the single
draw and a batch of two draws that changed fragment buffer offset and
`vertexStart`. The second image had 1,024 red, 128 green and 2,944 blue pixels
and intact buffer guards. The sandboxed offline triangle and compiler probes,
the live clear probe and all five AIR tests also passed.

## Premultiplied source-over

The render pipeline accepts additive RGB and alpha blending with source
factor one and destination factor one-minus-source-alpha. C597 attachment
state follows the per-target blend equations in Mesa's `nvk_cmd_draw.c`.

`nvd-metal-triangle --live` drew a half-alpha red triangle over a half-alpha
blue target. Readback confirmed the blended RGB and alpha on all 1,152
triangle pixels, 2,944 untouched background pixels and intact allocation
guards. The sandboxed `--offline` probe passed and rejected an unsupported
blend equation at pipeline creation.

## IOSurface staging path

The Metal `newTextureWithDescriptor:iosurface:plane:` entry point accepts a
packed, non-planar BGRA8 or RGBA8 surface in shared storage. C597 renders into
a buffer with 128-byte-aligned pitch. After the GPU fence completes, NVDMetal
copies the rendered rows into a locked IOSurface. Commands with a failed
submission skip the copy. Each command buffer permits one IOSurface target.

`nvd-metal-render --live` and `nvd-metal-render --offline-iosurface` passed
a BGRA clear with a 192-byte IOSurface pitch, intact row padding, and no
surface update after a rejected draw. The offline test uses an RM mock and
allows the Apple IOSurface user client. WindowServer still needs IOAccel2
resources, memory maps, queues and presentation.

The IOSurface pass now accepts `MTLLoadActionLoad` as well. It copies existing
surface rows into the staging target before submission, then stores the new
rows after the fence. The live probe rendered a half-alpha triangle over the
existing surface and read back 205 blended pixels. This exercises the
load/render/store sequence used by a compositor for an IOSurface target.
## WindowServer compositor SPI findings (25G342)

The first boot with NVDMetal selected by WindowServer exposed a missing
IOAccel device selector.  WindowServer crashed repeatedly in
`CompositorMetal::new_compositor` with:

```text
-[NVDMTLDevice supportPriorityBand]: unrecognized selector
```

The crash reports were `/Library/Logs/DiagnosticReports/WindowServer-2026-12-11-170543.ips`
through `171141.ips` (24 reports).  The selector is `c16@0:8` in
`MTLIOAccelDevice`; the implementation returns `NO` because this backend has
fixed queue priority.  Static inspection of `new_compositor` also found
`setCompletionQueue:`, `setSubmissionQueue:`, `setGPUPriority:`,
`compilerPropagatesThreadPriority:`, `maxTextureWidth2D`,
`maxTextureHeight2D`, and `newDepthStencilStateWithDescriptor:`.  NVDMetal now
implements or inherits all of these with measured encodings.  The 2D limits
are 16384, matching `NVDMTLTexture` validation.  Completion callbacks can be
redirected to a dispatch queue and preserve scheduled-before-completed order.

This build accepted only depth compare `Always`, disabled depth writes and
stencil operations `Keep`. The [RenderBox fix](RENDERBOX-NULL-IMP.md#depthstencil-state-creation)
later removed those restrictions. The encoder still rejects states from
another NVDMetal device without submitting a partial command buffer.

Verification:

- `bash tools/build-metal.sh`: signed bundle and host tests built.
- Sandboxed `nvd-metal-test`: all 9 phases passed, including the compositor
  callback queue/order/reset test, disabled depth/stencil color pass, foreign
  state rejection, and 1100 mock submissions.
- Runtime selector manifest reports:
  `supportPriorityBand c16@0:8`, `setCompletionQueue: v24@0:8@16`,
  `newDepthStencilStateWithDescriptor: @24@0:8@16`, and 16384×16384 limits.

Only the user-space bundle was installed after this fix.  The prior bundle is
backed up at `/var/backups/nvdriver-metal-desktop.9xDEhXPx`.  NVDCore and
NVDFramebuffer remain removed after the recovery boot, so no live compositor
or GPU queue test is possible until those kexts are separately repaired and
the user authorizes a reboot.

## BAR1 failure and eight-color scanout (2026-12-11)

After reinstall and reboot, the expected Core/Framebuffer/Accel2 UUIDs were
loaded. Firmware had not started: `/usr/local/bin/nvd-fwload` had also been
removed during recovery. Both fwload and nvd-smi were rebuilt and restored.
Manual level-9 staging succeeded, but native display logged
`BAR1 identity failed status=0x40` with a successful root rollback, then
continued to allocate a carved VRAM scanout. The user immediately reported
eight color bars. GPU API checks failed memory allocation; the earlier
WindowServer SPI fix did not repair this separate display failure.

`DisplaySession::start_session` now propagates BAR1 validation failure before
opening any display RM client or publishing a channel. It stops hotplug polling
for this failed session. The regression verifies restored root contents,
no active display, no new display allocations/rings and no started scanout.
All 37 nv-xnu tests passed. `build-kext.sh --verify` passed with 439/439 imports
resolved and no SIMD/MMX/red-zone findings.

Installed Core UUID `FC43B444-B824-3982-A2BF-C76EB974B979` is present in AuxKC.
Backup: `/var/backups/nvdriver-core-fb-reinstall.UGgIP3Hi`. The running kernel
still uses the preceding Core until reboot. `org.nvdriver.fwload-once` is
temporarily disabled in launchd to recover a firmware-free desktop at the
next boot. Do not treat a successful recovery boot as a Metal test. BAR1
mapping and full GPU desktop composition remain unresolved.
