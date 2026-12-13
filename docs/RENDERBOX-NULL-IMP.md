# RenderBox encoder, depth/stencil and resource regressions

## NULL encoder

On 25G342 the SecurityAgent report from 2026-12-13 10:36:08 matches
RenderBox 7.4.25 UUID E86B1DB1-98C5-3EAD-9A40-01A8C92A8FC5.
Image offset 0x14e30f (RenderQueue::encode +2181) is the return address
of the indirect call at 0x14e30d. RSI names `setScissorRect:`. RDI
(receiver), RAX (IMP) and RIP are zero.

RenderFrame::encode requests a render encoder at 0xe3e79. The cache
initializer at 0x614a stores the receiver and 15 `methodForSelector:`
results, including the scissor IMP at byte offset 0x18. All 15 methods
existed on the original NVDMetal class. An empty pass reproduced both
null pointers offline with the matching bundle UUID
0A0A8D08-BFB6-34A8-99C1-3179C79242F0. The report does not identify the
live descriptor or establish why that encoder was nil.

## Selector audit

Compared all 998 RenderBox selector references against the runtime Metal
protocols, SPI and NVDMetal classes. Counts include shared names and
indicate possible calls, not observed execution. The rebuilt bundle had
no missing matches or mismatched protocol encodings.

| Interface | Protocol matches | Changes |
| --- | ---: | --- |
| Render encoder | 22 | Preserve the encoder on pass rejection. Bind independent texture and sampler slots. A nil visible function table clears the buffer slot. Reject non-nil tables. |
| Compute encoder | 5 | Common encoder methods only |
| Blit encoder | 8 | Common methods, mip generation, synchronization and texture copy already present |
| Command buffer | 20 | Decline optional debug encoding. Report submission status for the event-aware queue. |
| Device | 30 | Decline unsupported no-copy texture imports without consuming caller storage |

## Depth/stencil state creation

The reported 2026-12-13 11:07:24 SecurityAgent abort on 25G342 reached
`RB::Device::depth_stencil_state`. NVDMetal returned nil for depth writes,
non-Always comparisons or active stencil operations. It now copies the
depth settings and both stencil faces at creation. The encoder tracks
the binding independently of the stencil references. Color-only draws
keep both tests and depth writes disabled.

Pipeline creation accepts depth and stencil format declarations for the
device's supported formats. Passes with actual depth or stencil textures
still fail before submission. Sampler comparison filtering is a separate
feature and remains unsupported.

## Resource cache pruning

The 2026-12-13 11:19:15 SecurityAgent report records RenderBox
`RB::Resource::set_volatile(bool) + 65` at image offset 0x84855.
RenderBox 7.4.25 loads `setPurgeableState:` at 0x84845 and calls it at
0x8484f. On restore it queries `KeepCurrent` and checks for `NonVolatile`.

The BSD NVDriver implementation in `NVMTLResources.mm` forwards views to
their parent and relies on Metal's IOAccel classes for the allocation.
NVDMetal uses `_MTLResource` instead. Buffers and textures now share
synchronized state through their backing allocation or heap. Volatility
permits eviction but the backend keeps memory resident.

On 25G342 the measured selector loads in RenderBox, QuartzCore and
SkyLight matched the rebuilt buffer, texture, resource, device and
command-buffer protocol encodings. The SecurityAgent executable itself
only matched the generic names `length` and `name`. Static matches do
not establish live execution. VM reassignment returns `KERN_NOT_SUPPORTED`.
SkyLight's general-purpose IOSurface buffer factory returns nil because
direct import is limited to read-only sampling.

## Offline verification

Both `bash tools/build-metal.sh` and `bash tools/build-metal-test-app.sh` passed.
All seven commands passed with the rebuilt bundle. The sandbox denied
IOKit opens except for IOSurfaceRootUserClient in the IOSurface test.

- `nvd-metal-test` checked cached IMPs and their ABIs, called the scissor
  IMP directly and verified that rejected batches suppress earlier clears.
  It also checked all eight depth comparisons, writes, two-sided stencil
  snapshots, color clears and foreign-device rejection.
- The same test passed purge, alias and metadata checks on both mock
  backends. `nvd-metal-render --offline-iosurface` also passed purge and
  restore through views of direct and staged IOSurface textures.
- `nvd-metal-triangle --offline` checked pipeline formats, stencil references
  across bind and reset, disabled tests and writes, and texture and sampler slots.
- `nvd-metal-render --offline`, `nvd-metal-render --offline-iosurface`,
  `NVDMetalTest --offline`, `nvd-metal-compute --offline` and
  `nvd-metal-graphics-compiler` passed.
- `git diff --check -- userspace/metal` passed.

Live SecurityAgent rendering and GPU execution remain unverified.
