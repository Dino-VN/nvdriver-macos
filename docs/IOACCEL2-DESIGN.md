# IOAcceleratorFamily2 design

Measured on 2026-12-09 on macOS 26.7.3 (25G342), x86_64, with the Xcode 26.5 SDK.
IOAcceleratorFamily2 is version 487.4.4 according to its system bundle plist.

[Current boot, hardware readbacks and remaining desktop work](M5I-DESKTOP.md)

## Sandbox matching

Both `iokit-registry-entry-class` and `iokit-registry-entry-class-prefix` matched the
**opened user client's inheritance chain** under `iokit-open`. The type-0 opens
were `IOSurfaceRoot` → `IOSurfaceRootUserClient` and `IOPMrootDomain` →
`RootDomainUserClient`. `IOObjectCopySuperclassForClass` reported
`IOUserClient2022` → `IOUserClient` → `IOService` → `IORegistryEntry` →
`OSObject` above both leaves.

| Profile case | Result on both services |
|---|---|
| Allow default | `0x00000000`, exit 0 |
| Blanket deny of `iokit-open` | `0xe00002e2` (`kIOReturnNotPermitted`), exit 1 |
| Deny plus exact allow for provider class or `OSDictionary` | Denied |
| Deny plus exact allow for leaf or any listed superclass | Allowed |
| Deny plus prefix allow for leaf prefix, `IOUser`, `IOSer`, or `IOReg` | Allowed |
| Deny plus prefix allow for `ZZNVDProbe` | Denied |

WindowServer's `IOAccel` prefix rule should therefore match a genuine subclass
with an NVD-prefixed leaf name, or a client instantiated by the family itself.
Admission of a new client under the complete WindowServer profile remains
unverified. [WindowServer profile findings](WINDOWSERVER-SANDBOX.md)

## Kernel class ABI

The kext executables are in `/System/Library/KernelCollections/SystemKernelExtensions.kc`
(`SKC`). `kmutil inspect --show-fileset-entries -S "$SKC"` and `otool -l "$SKC"`
identify `com.apple.iokit.IOAcceleratorFamily2` at file offset `0x14b65000`.
`nm -m "$SKC"` identifies each `Class::superClass`. Its chained pointer targets
the parent class's `gMetaClass` in the SKC or the adjacent
`BootKernelExtensions.kc` (`nm -m`). The sizes below are the fourth argument to
`OSMetaClass::OSMetaClass` in each `Class::MetaClass::MetaClass` (`otool -tV`
on the family fileset image).

| Class | Direct base | Instance size |
|---|---|---:|
| `IOGraphicsAccelerator2` | `IOAccelerator` | `0xdd8` |
| `IOAccelDevice2` | `IOUserClient` | `0x188` |
| `IOAccelSharedUserClient2` | `IOUserClient` | `0x168` |
| `IOAccelSubmitter2` | `IOUserClient` | `0x568` |
| `IOAccelContext2` | `IOAccelSubmitter2` | `0x10a8` |
| `IOAccelCommandQueue` | `IOAccelSubmitter2` | `0x6a8` |
| `IOAccelSurface` | `IOUserClient` | `0x1338` |
| `IOAccelSurfaceMTL` | `IOUserClient` | `0x340` |
| `IOAccelDisplayMachine` | `IOService` | `0x178` |
| `IOAccelEventMachine2` | `OSObject` | `0xf0` |
| `IOAccelEventMachineFast2` | `IOAccelEventMachine2` | `0xd30` |
| `IOAccelTask` | `OSObject` | `0x258` |
| `IOAccelMemory` | `OSObject` | `0xb0` |
| `IOAccelSysMemory` | `IOAccelMemory` | `0x198` |
| `IOAccelVidMemory` | `IOAccelMemory` | `0x110` |
| `IOAccelDisplayPipe` | `IOService` | `0x318` |
| `IOAccelMemoryMap` | `OSObject` | `0x118` |
| `IOAccelResource2` | `OSObject` | `0x180` |

The measured vtable has 350 slots from the address point. The verifier
cross-checks slots 0–349 in the family and both direct subclasses,
`IntelAccelerator` and `AMDRadeonX6000_AMDGraphicsAccelerator`. Two unnamed
AMD targets at slots 209 and 319 are identified by their unslid SKC addresses.
The family vtable has 17 `__cxa_pure_virtual` entries at 271, 273, 307, 310,
312–314, 320, 324–328, 332–334, and 337. The SDK supplies the first 266 slot
declarations. The private header declares the appended slots and asserts the
measured sizes and 8-byte alignment of the classes it uses. Result types of
some inherited methods remain opaque to the NVD implementation.
[Measured mangled symbols](../kernel/kext/NVDAccel2/IOAcceleratorFamily2_25G342.vtables.tsv)
[C++ declarations](../kernel/kext/NVDAccel2/IOAcceleratorFamily2_25G342.hpp)

## Desktop and Metal connections

Kernel types come from `IOGraphicsAccelerator2::newUserClient` in the SKC
(`0x14ba2eae`, cases 0–9 at `0x14ba36bc`, explicit cases 0x20 and 0x21).
The caller uses `IOServiceOpen`, followed by `IOConnectCall*Method` on the
returned connection. The helper symbols were checked with `dyld_info -disassemble`
on IOKit and `/System/Library/PrivateFrameworks/IOAccelerator.framework/Versions/A/IOAccelerator`.

| Open type | Family path and user client | User-space helper and first methods |
|---|---|---|
| `0`, `0x20` | `newSurface()` → `IOAccelSurface` for 0. Family allocates `IOAccelSurfaceMTL` for 0x20. | IOKit `IOAccelCreateSurface` derives the type from the surface mode and then calls selector 7 (`set_id_mode`). |
| `2` | `new2DContext()` → `IOAccel2DContext2 : IOAccelContext2`. | Legacy 2D path. WindowServer use is unverified. |
| `4` | Family allocates `IOAccelDisplayPipeUserClient2`. | `IOAccelDisplayPipeCreate` opens then calls selector 0. |
| `5` | `newDevice()` → `IOAccelDevice2`. | `IOAccelDeviceCreateWithAPIProperty` uses selectors 9 (API property, 16 B input), 2 (event machine, 600 B output), 0 (config, 64 B output), and 7 (device info, 24 B output). |
| `6` | `newSharedUserClient()` → `IOAccelSharedUserClient2`. | `IOAccelSharedCreate` reads selector 9 (16 B shared info). Selectors 0 and 7 create resources and shmem. |
| `8` | `newCommandQueue()` → `IOAccelCommandQueue`. `connectClient` starts the queue after linking a type-6 shared client from the same task and accelerator. | `IOAccelCommandQueueCreateWithQoS` calls `IOConnectAddClient(queue, shared)`, sets the async notification port (0) and exchanges queue info (5). `IOAccelCommandQueueSubmitCommandBuffers` uses selector 1. |

The selector evidence is in SKC `IOAccel{Surface,SurfaceMTL}::sSurfaceMethods`,
`IOAccelDevice2::sDeviceMethods`, `IOAccelSharedUserClient2::sSharedMethods`,
and `IOAccelCommandQueue::sCommandQueueMethods`. [Dispatch tables](metal-abi-dumps/kernel-userclient-selectors.txt)

`Metal.framework/Versions/A/Metal` defines `MTLIOAccelDevice : _MTLDevice` and
`MTLIOAccelCommandQueue : _MTLCommandQueue`. In the
`dyld_shared_cache_x86_64h`, the ObjC method records and `llvm-objdump -d`
identify the following call sites. The stub names match `dyld_info -imports`.

| Metal method | Imported call |
|---|---|
| `-[MTLIOAccelDevice initWithAcceleratorPort:]` | `IOAccelDeviceCreateWithAPIProperty` at `0x7ff80f47581d` |
| `-[MTLIOAccelDevice lazyInitialize]` | `IOAccelSharedCreate` at `0x7ff80f5a0df9` |
| `-[MTLIOAccelCommandQueue initWithDevice:descriptor:]` | `IOAccelCommandQueueCreateWithQoS` at `0x7ff80f47d2c2` |

The Apple `AMDMTLBronzeDriver`, `AMDRadeonX6000MTLDriver`, and
`AppleIntelKBLGraphicsMTLDriver` bundles in `/System/Library/Extensions` import
`OBJC_CLASS_$_MTLIOAccelDevice`. Their principal classes in `Contents/Info.plist`
are `BronzeMtlDevice`, `GFX10_MtlDevice` (through `GFXAAMD_MtlDevice`), and
`MTLIGAccelDevice`. [Framework and vendor ObjC dumps](METAL-PLUGIN-ABI.md#2-user-space-objc-class-hierarchy)

`CoreDisplay.framework` imports `IOAccelDeviceCreate`, `IOAccelCreateSurface`,
and `IOPresentmentCreateForRegistryID`. `QuartzCore.framework` and
`SkyLight.framework` also import `IOAccelCreateSurface`. The private
`IOPresentment.framework` imports `IOAccelDisplayPipeCreate` (all
`dyld_info -imports`). These are statically identified desktop paths. The actual
open sequence depends on the selected display path and remains unverified.

## NVDAccel2 implementation

The TU106 personality uses the `IOAccelerator` match category.
`probe` and `start` require `nvdaccel2=1`, with `-nvdoff` and
`-nvdacceloff` taking precedence. The service publishes the `NVDMetal`
plugin properties only with `nvdmetal2=1` and a ready same-provider NVDCore
session. It removes the family's legacy
2D plugin property before registration.
[Personality](../kernel/kext/NVDAccel2/Info.plist)
[Lifecycle and factories](../kernel/kext/NVDAccel2/NVDAccel2.cpp)

- Family `start` calls `configureDevice`, `populateAccelConfig`, and the
  display, event, statistics, and kernel-task factories. NVDAccel2 uses a
  normally headless `IOAccelDisplayMachine`, the family statistics class, and a
  fast event machine with one CPU-backed stamp and a zero progress timer
  interval. A successful start enables the family's metadata paths before
  registering the service.
- Type 5 uses the family's `newDevice` and maps the descriptor returned by
  `getStampMemory` at byte offset zero. The event-machine selector uses the
  family's `IOAccelDeviceTestEventFast` name and reports one stamp. Type 6
  uses the family's `newSharedUserClient` and `newShared`. Kernel and user
  tasks each receive [one GPU address range](IOACCEL2-MAP.md).
- The accelerator supports types 5 and 6 plus the gated type-8 queue and
  type-32 Metal surface. The [experimental display pipe](IOACCEL2-PIPE.md)
  admits type 4 after binding one verified framebuffer. Type 0 stays disabled.
- On 25G342 the family `IOAccelSysMemory::MetaClass::alloc` returns null.
  `createSysMemory` calls accelerator slot 332 then memory slot 35 for init
  and releases the object on failure. NVDAccel2 supplies a concrete subclass
  requiring permission-aware map reuse. The verifier checks all 66 slots
  against the [memory tables](../kernel/kext/NVDAccel2/IOAcceleratorFamily2_25G342.memory-slots.tsv).

`bash tools/build-accel2-kext.sh --verify` passed on 25G342. It compiled
the size assertions, resolved 724/724 imports with `kmutil libraries`
(367 supplied by IOAcceleratorFamily2), matched `OSBundleLibraries`, and
found zero XMM/YMM/ZMM, MMX, or negative stack-pointer accesses in
`otool -tV`. The Python verifier read the installed collections and linked
bundle directly. It matched 350/350 accelerator slots against the family
and cross-checked all 350 against each vendor. It also matched the linked
display and event helpers at 284/284 and 95/95 slots. These three compiled
vtables contain zero pure-virtual entries. Swapping the linked
`newSharedUserClient` and `newDevice` entries in a scratch copy caused
the verifier to reject slot 322.
[Build command](../tools/build-accel2-kext.sh)
[Verifier](../kernel/kext/NVDAccel2/verify_vtable.py)

The host-only `$HOME/nvd-build/accel2-abi/lifecycle_mock` passed checks for
boot-argument precedence, type-5 stamp metadata, type-6 task creation,
allocation and property failures, and cleanup against mocked family calls.

AuxKC admission, startup, teardown and WindowServer behavior for this
revision remain unverified. Earlier type-5 and type-6 tests are recorded below. The family paths above were
traced in the SKC disassembly.

### Type-0 surface experiment rollback

On 2026-12-12, a diagnostic build temporarily admitted type 0 and attempted
to allocate the family `IOAccelSurfaceMTL` metaclass for that path. After
reboot, the machine recorded a kernel panic in `ipc_right.c:831`
(`ipc_right_terminate: strange type`) while `com.apple.ColorSyncXPCAgent`
was exiting. `org.nvdriver.NVDAccel2` was loaded at the time. The report does
not identify a direct NVDAccel2 frame, so causation remains unproven. The
type-0 allocation experiment was removed, NVDAccel2 was excluded from the
Auxiliary Kernel Collection, and the known-good NVDCore/NVDFramebuffer set was
restored. Further type-0 work requires a dedicated user-client lifetime and
resource implementation before another live boot test.

The follow-up guarded build keeps NVDAccel2 registered for matching but gates
every user-client open on a published NVDCore service. This prevents a stale
AuxKC accelerator from serving clients after a partial recovery. On the
2026-12-12 reboot it registered without a new panic. Type-5 device, type-8
queue, and type-32 Metal-surface probes passed. Live NVDMetal render and
compute tests also passed. Type-0 remains intentionally unsupported.

### Shared-memory probe and GPU resource boundary

`IOAccelSharedCreateDeviceShmem` in IOAccelerator.framework calls selector 7
with one scalar byte count. Its 16-byte reply has the client address, mapped
length and namespace ID at offsets 0, 8 and 12. Selector 8 takes one scalar
namespace ID and returns no output. The SKC's `IOAccelShared2::create_shmem`
creates a task-owned `IOAccelDeviceShmem`; its `init` maps an Apple buffer
memory descriptor into the task. This provides CPU shared memory and does
not pass through the driver's resource or GPU map factories.

`bash tools/build-accel2-kext.sh --verify` builds `nvd-ioaccel2-probe` under
`$HOME/nvd-build`. The probe opens only `NVDAccel2` type 6, reads selector 9,
allocates one page, checks its first and last bytes, and destroys it. Its
`--self-test` mode passed with `iokit-open` denied, using a local Mach VM
mapping to verify read/write and unmapped address rejection. The live mode
reported `SKIP` because NVDAccel2 was not registered in the active boot.

The same static build matched all 57 `IOAccelMemoryMap` slots and 79
`IOAccelResource2` slots against SystemKC. The mapping class has required
commit, release and update operations at slots 46–48. The resource class
has seven pure virtuals at slots 58 and 60–65. The family calls slot 35 to
initialize a newly allocated map and slot 39 for a newly allocated resource.
The NVD factories now use [NVDCore mappings](IOACCEL2-BRIDGE.md) for
system descriptors and a bounded [scanout resource](IOACCEL2-PIPE.md).

### Diagnostic installation on 2026-12-11

The first AuxKC build rejected the two non-exported accelerator lock
wrappers. NVDAccel2 now calls the exported `enableAccelerator()` during
startup before accepting user clients. The event progress interval is zero.
`bash tools/build-accel2-kext.sh --verify` passed, and the signed diagnostic
kext and probe were installed with the user's approval.

`kmutil inspect` verified NVDAccel2 UUID
`4738201F-AE7E-3495-9523-5B127B3D0A16` in the new AuxKC and verified the
seven preceding entries by identifier, path and UUID. Previous AuxKC backup:
`/var/backups/nvdriver-accel2.hC8uZxlk/AuxiliaryKernelExtensions.kc`.
`/usr/local/bin/nvd-ioaccel2-probe --self-test` passed after installation.

After rebooting with `nvdaccel2=1` and `nvdmetal2` unset, `ioreg -r -c NVDAccel2`
reported the service registered, matched and active. The installed UUID matched
the loaded kext. `/usr/local/bin/nvd-ioaccel2-probe` passed on hardware with
the following result:

```text
PASS: NVDAccel2 type 6 shared info and 4096-byte shared-memory allocation, read/write and destroy
```

This verifies type 6 and its CPU shared-memory path. IOAccel resource creation,
GPU mappings, command submission and WindowServer presentation remain pending.

The same probe now supports type 5. It opens `IOAccelDevice2`, sends the
16-byte `Metal` API property used by MTLIOAccelDevice, reads the 64-byte
device configuration and 24-byte device info replies, then reads the mapped
event stamp. On the active boot it passed:

```text
PASS: NVDAccel2 type 5 Metal API property, device config/info and mapped event stamp (0)
```

Both type-5 and type-6 probes passed with `iokit-open` denied except for the
`IOAccel` class prefix. This verifies the class-matching rule on these two
clients. Admission under the complete WindowServer profile remains untested.
Queue type 8 still needs command descriptor submission and completion
stamps backed by NVDCore's live GPFIFO queue.

The 25G342 queue ABI is captured in
`IOAcceleratorFamily2_25G342.queue-slots.tsv`. `IOAccelCommandQueue` has 337
address-point slots. Its live path starts at slot 316 `commandQueueStart`,
parses shared segment lists at slots 318 and 326, and dispatches kernel
commands through slots 320, 321, 327 and 328. The external queue methods are
selector 0 notification port, selector 1 submit command buffers, selector 3
queue info, selector 4 quality of service and selector 5 set/get info. These
slots define the next kernel implementation boundary.

The diagnostic queue admits type 8 with `nvdqueueprobe=1` and allows selectors
0, 3, 4 and 5. It rejects selector 1 before the family parser. `bash
tools/build-accel2-kext.sh --verify` resolved 533 imports and matched all 337
diagnostic queue vtable slots on 25G342.

`kmutil inspect` verified queue build UUID `7D1E45F8-D6E1-3A98-B44D-1706865BA169`
in the installed AuxKC. The seven other entries matched the preceding
collection by identifier, path and UUID. The preceding AuxKC, NVDAccel2 bundle
and probe are backed up under `/var/backups/nvdriver-accel2-queue.vIjbboJH`.
After reboot, `kmutil showloaded` reported the queue build UUID. The installed
probe passed `--self-test`, the type-6 check and `--device`. This boot lacked
`nvdqueueprobe=1` and `--queue` returned `kIOReturnUnsupported` (`0xe00002c7`).
On the next boot, `nvdqueueprobe=1` allowed type 8 to open. The initial probe
received `kIOReturnNotReady` (`0xe00002d8`) because the queue had no linked
shared client. The probe now follows `IOAccelCommandQueueCreateWithQoS` and
calls `IOConnectAddClient(queue, shared)` before selectors 3 and 4.
`/usr/local/bin/nvd-ioaccel2-probe --queue` passed repeatedly with distinct
queue IDs and also passed under the `IOAccel`-prefix sandbox profile. Type 5
and type 6 passed again on the same boot.

### NVDMetal submission over the accelerator port

On `NVDAccel2`, `initWithAcceleratorPort:` opens a type-8 queue and a type-6
shared client on the supplied service. Selectors `0x100` through `0x108`
forward RM version, object and mapping requests to a task-owned NVDCore client
on the same PCI provider. The queue closes that client and its mappings during
teardown. Firmware and RM events are outside this selector range.

NVDMetal uses the resulting mappings for the existing TU106 GPFIFO path. The
backend publishes its pushbuffer, rings the existing Turing doorbell and waits
for the GPU-written semaphore before reporting completion. Apple selector 1
still rejects vendor command descriptors. IOAccel GPU resource factories and
WindowServer presentation remain pending.

`bash tools/build-kext.sh --verify --with-firmware` passed with 439/439 imports.
`bash tools/build-accel2-kext.sh --verify` passed with 534/534 imports and
337/337 queue vtable slots. `bash tools/build-metal.sh`, 35 `nv-xnu` tests,
9 RM API tests, the sandboxed Metal mock suite and the `--offline-iosurface`
render probe passed. The IOSurface run used the normal process profile because
the blanket IOKit deny profile rejected `IOSurfaceCreate`.

`kmutil inspect` verified NVDCore `98E66F4A-6A33-31E7-B34C-B2D09F6646C5` and
NVDAccel2 `1703BF7D-4441-3B49-BEA1-18BDDF120069` in AuxKC. All six other
entries matched their preceding identifiers, paths and UUIDs. Backup:
`/var/backups/nvdriver-metal-bridge.oji0zd9k`. After reboot with
`nvdqueueprobe=1`, the first run returned `NV_ERR_NOT_SUPPORTED` at VASpace
allocation while `nvd-smi --json` reported zero VRAM and no GSP telemetry.
The kernel log then recorded a level-9 `StageFirmware` bring-up.
`nvd-smi --json` reported 6,144 MiB VRAM and live temperature.

```sh
"$HOME/nvd-build/nvd-metal-render" --accel2 \
  /Library/GPUBundles/NVDMetal.bundle/Contents/MacOS/NVDMetal
```

The command passed GPU completion, RGBA/BGRA clear and readback, IOSurface
load and store, and 205 blended pixels. It also passed via `sandbox-exec`
with IOKit opens limited to the `IOAccel` class prefix and
`IOSurfaceRootUserClient`. The accelerator had no `MetalPluginName` property
during these tests.

### Drawable completion

NVDMetal dispatches the immediate, host-time and minimum-duration
`presentDrawable` variants after the synchronous GPU fence and IOSurface
store. Failed command buffers release their pending drawables without
presenting them. `bash tools/build-metal.sh` and the sandboxed Metal mock
suite passed. `nvd-metal-render --offline-iosurface` and the installed
`nvd-metal-render --accel2` path verified all three variants with probe
drawables, pixel visibility at the callback and rejection on command errors.

An isolated preflight assigned the live NVDMetal device to a 64×64
`CAMetalLayer`. With the layer attached to a visible window, QuartzCore logged
an allocation failure for a packed BGRA8 IOSurface. A device factory trace
showed `MTLStorageModeManaged` and `MTLTextureUsageUnknown`. After accepting
that descriptor in the texture factory and render encoder, `nextDrawable`
returned a real drawable, the command buffer completed and the render probe
read `255,0,0,255` from the drawable's BGRA8 texture. `presentDrawable:` ran,
but `presentedTime` stayed at zero, including with `presentsWithTransaction`
enabled. WindowServer discovery, surface flush, display pipe transactions
and the Apple IOAccel GPU resource factories remain pending.
[Current initializer](../userspace/metal/NVDMetal/src/NVDMTLDevice.m)

### System Metal discovery

With `nvdmetal2=1`, NVDAccel2 advertised `NVDMetal` and `NVDMTLDevice`.
`MTLCreateSystemDefaultDevice()` returned nil before level-9 firmware
bring-up. After bring-up, the first build failed at `_setAcceleratorService:`
and then at the `MTLDeviceSPI` conformance check. The installed bundle now
implements the registration hook and adopts Metal.framework's runtime
protocol. [Discovery ABI](METAL-PLUGIN-ABI.md)

After `nvd-fwload --level 9`, `$HOME/nvd-build/nvd-system-metal` used
`MTLCreateSystemDefaultDevice()` without preloading the bundle, returned the
RTX 2060 as `NVDMTLDevice`, and verified all 4,096 bytes of a GPU blit fill.
The installed bundle also passed `codesign --verify --deep --strict` and the
sandboxed Metal mock suite. The preceding bundle is backed up under
`/var/backups/nvdriver-metal-discovery.othN2hSE`.

WindowServer started before firmware bring-up on this boot. `lsof` found no
mapping of the installed NVDMetal binary in that process. The WindowServer
log for the active boot had no `Metal compositor activated` entry.

### Helium GPU process on 25G342

`lsof` and `ioreg -r -c NVDAccel2 -d 3 -l` showed that the Helium main
process mapped NVDMetal and opened a type-8 queue. Its GPU helper ran with
`--use-gl=disabled`. A fresh profile started with `--use-gl=angle
--use-angle=metal --ignore-gpu-blocklist` reproduced EGL initialization
failure. macOS logged `Library Load Constraint Rejection` for the ad-hoc
NVDMetal bundle in the GPU helper. The native `nvd-system-metal` probe
still passed the 4,096-byte GPU blit and readback.

`codesign -dv --verbose=4` and `codesign -d --entitlements :-` confirmed
the helper has a library load constraint and already carries
`com.apple.security.cs.disable-library-validation`. Reading slot 11 of
the helper's Mach-O code signature and running `openssl asn1parse -inform
DER` showed two accepted identities for external libraries: Helium's team
`S4Q33XPHB4`, or team `EQHXZ8M8AV` with signing identifier `libwidevinecdm`.
An independently signed NVDMetal bundle falls outside this constraint.

The public HighDelay packaging script also uses ad-hoc signing for its Metal
bundle. It signs the nested `nvmtl-air-dis` executable and reseals the bundle
with `--deep` after staging the helper. This packaging step supplies no Team
ID for the Helium helper's library constraint. NVDMetal contains a single
executable, and `codesign -dv --verbose=3` and `codesign --verify --deep
--strict` confirmed its existing ad-hoc signature. [HighDelay packaging script](https://github.com/HighDelay/nvidia-macos-driver-nvk/blob/c14b4fed4895c59505b0cfe189f2e6caa5dadaa7/package/finish_package.sh#L31-L42)

An ad-hoc signed test copy of Helium with a fresh profile reached NVDAccel2
from the GPU helper. With `--use-gl=angle --use-angle=metal`, ANGLE still
returned `EGL_NOT_INITIALIZED`. The test with
`--disable-angle-features=disableMetalOnNvidia` reached the device's depth
format query, then sampler creation. NVDMetal now reports one supported
sample per pixel, reports no Depth24Stencil8 support, and returns nil for
unsupported sampler creation. The next launch reported `Failed to allocate
sampler` from Dawn's Metal backend when creating the Graphite context.
Testing `--disable-skia-graphite` left the helper on `--use-gl=disabled`.

`bash tools/build-metal.sh`, `nvd-metal-render --offline-iosurface`, and the
installed `nvd-system-metal` GPU blit and 4,096-byte readback passed after
these API changes. Hardware sampler bindings and accelerated browser
compositing remain pending.

### Sampled texture test app

NVDMetal compiles normalized implicit-LOD `texture2d<float>.sample` in a
fragment shader for texture and sampler slot 0. The measured AIR 2.8 call
`air.sample_texture_2d.v4f32` has nine operands and returns a color and a
status byte. This path accepts the measured zero offset and LOD modifiers
and lowers extraction of color index 0. The RM backend uses Mesa nil for
the linear texture descriptor and saves separate texture and sampler
tables for each draw until the submit fence completes. Direct bindings
support one mip level, RGBA8/BGRA8 UNORM, normalized coordinates, and
nearest or linear filtering. Argument buffers are outside this subset.

```bash
bash tools/build-metal.sh
bash tools/build-metal-test-app.sh
app="${NVD_BUILD:-$HOME/nvd-build}/NVDMetal GPU Test.app"
"$app/Contents/MacOS/NVDMetalTest" --offline
"$app/Contents/MacOS/NVDMetalTest" --verify
open "$app"
```

On 25G342, offline encoding passed and rejected a missing sampler. The
normal app used its bundled build through NVDAccel2 and passed readback
of all 40,960 pixels, including 10,856 nearest-filtered and 3,070
linear-filtered pixels. The target guards and row padding were intact.
The AppKit window displays the readback from a separate test process.
This keeps AppKit’s system bundle load from selecting the installed
NVDMTLDevice class for the bundled driver test.

The expanded app reports one result per Metal test. On RTX 2060,
`NVDMetalTest --verify` passed five checks with the bundled driver:

- Texture sampling reproduced the 40,960-pixel readback above.
- Two source-over passes on an RGBA8 target produced 29,440 transparent
  pixels, 7,524 pixels at 50% alpha, and 3,996 overlapping pixels at 75%
  alpha. Buffer guards and row padding were intact.
- The IOSurface load action preserved an externally updated pixel.
  The store action returned the expected blend and alpha.
- Blit copied 512 bytes, filled 192 bytes, preserved untouched ranges,
  and ran one completion callback.
- Both compute dispatch methods returned 256 exact sums in total and
  preserved the output guards.

The same render pipeline descriptor was rejected when altered to request
a Depth32Float attachment, 4× MSAA, or a second color target. The app
shows those results as Unsupported. The checkerboard in the alpha preview
is drawn by AppKit behind the RGBA readback.

The same executable with `--system --verify` uses
`MTLCreateSystemDefaultDevice()`. On the currently installed older bundle,
that selected NVDMetal. Alpha blending, IOSurface load/store, blit, and
compute passed. Texture sampling failed at sampler creation. The
separate `nvd-system-metal` probe passed a 4,096-byte blit readback.
Helium compositing remains unverified.

### Desktop integration on 2026-12-11

Dock and `com.apple.dock.extra` repeatedly crashed in RenderBox queue
creation. A CoreImage probe reproduced a missing
`setBackgroundGPUPriority:` selector. Runtime method encodings from
`MTLIOAccelCommandQueue` on 25G342 are `c24@0:8Q16` for that setter and
`setGPUPriority:`, and `Q16@0:8` for their getters. NVDMetal now exposes
fixed-priority metadata and returns NO for priority changes. CoreImage also
required the `sharedMemorySize` and `dedicatedMemorySize` byte counts.
Shared memory reports host physical capacity and dedicated memory reports
the backend VRAM size. A CoreImage Metal context now initializes.

After queue initialization was repaired, a later RenderBox crash jumped
through address zero with selector `setScissorRect:` and a nil encoder.
NVDMetal had advertised Mac2 and every legacy feature set despite its
partial renderer. Family and feature-set queries now return NO until a
complete family is implemented. Dock remained at PID 17740 for over four
minutes after that correction, with no newer Dock crash capture than
15:54:09. Full desktop GPU compositing remains pending.

The installed bundle also supports device-created, single-level 2D
RGBA8/BGRA8 render targets through GPU-backed linear buffers. It preserves
the requested storage-mode metadata and the descriptor's `isDrawable`
SPI flag. Scissor rectangles are copied into each draw and encoded using
Mesa's C597 fields. DontCare load/store actions are accepted.

The system-device test app passed seven checks after installation. Its new
render-state test verified two independently clipped draws and a complete
DontCare-load overwrite across 40,960 pixels. A private target's submission
and storage metadata passed separately. The existing sampler, alpha,
IOSurface, blit and compute readbacks passed. The sandboxed Metal mock
suite and offline triangle/IOSurface probes also passed. The app reuses a
serial queue across API tests to limit retained context allocations.

A sequential queue-creation probe reached a method-buffer allocation
failure after five queues within one device lifetime. Private GR context
backing is retained until root FREE in the current kernel path. That
resource-lifetime limit remains a separate desktop integration issue.

The NVDAccel2 source now admits type 32 when `nvdmetal2=1`. On 25G342 the
family's `newUserClient` directly allocates `IOAccelSurfaceMTL`, calls its
init, attaches it and starts it. The existing family class supplies those
operations. `bash tools/build-accel2-kext.sh --verify` passed the linked
ABI and symbol checks. `nvd-ioaccel2-probe --surface-mtl` queries the new
client's state without submitting a surface shape or flush. The currently
loaded older kext rejects that open with `0xe00002c7`.

The installed CAMetalLayer probe completed a real drawable render and
read back BGRA `255,0,0,255`, but reported presentation time zero. Surface
admission and desktop presentation still require live verification with
the rebuilt kext.

NVDMetal was installed with its preceding bundle saved in
`/var/backups/nvdriver-metal-desktop.uMDMynto`. NVDAccel2 UUID
`03CF3922-B817-35D0-B7E3-FAFA91AECE69` was installed and verified in the
rebuilt AuxKC. The preceding kext and AuxKC are saved in
`/var/backups/nvdriver-accel2-surface.F9GmGG9k`. The collection comparison
preserved every other extension entry. Before the user-authorized reboot,
Dock PID 17740 had remained alive for 10 minutes 20 seconds.

After reboot, verify the loaded NVDAccel2 UUID and run:

```bash
/usr/local/bin/nvd-ioaccel2-probe --surface-mtl
"$HOME/nvd-build/NVDMetal GPU Test.app/Contents/MacOS/NVDMetalTest" --system --verify
"$HOME/nvd-build/nvd-cametal-preflight" /Library/GPUBundles/NVDMetal.bundle/Contents/MacOS/NVDMetal
```

### Verification after the surface-client reboot

The loaded NVDAccel2 UUID matched
`03CF3922-B817-35D0-B7E3-FAFA91AECE69`.
`nvd-ioaccel2-probe --surface-mtl` passed with state 1. The first system
Metal probe found no device because GSP had not started. The existing
launch daemon required a one-use marker which was absent after reboot.
After the authorized `nvd-fwload --level 9`, system Metal passed all
seven checks again. The installed launch daemon now stages firmware once
on each boot. Its prior plist is saved in
`/var/backups/nvdriver-fwload-everyboot.JTixVm8I`. Plist and shell syntax
checks passed. The changed startup behavior awaits the next boot.

The device's inherited `acceleratorPort` method returned zero.
The measured `_MTLDevice` implementation has encoding `I16@0:8` and
returns zero directly. NVDMetal now returns its retained NVDAccel2 service.
The API suite verifies that service's registry ID against the Metal
device's registry ID. The updated bundle is installed, with the preceding
version in `/var/backups/nvdriver-metal-desktop.UjqHg638`.

A visible CAMetalLayer test window displayed the blue drawable in a window
capture after a three-second run-loop wait. Its presentation handler ran,
but `presentedTime` remained zero. This proves visible drawable content;
display timing and WindowServer GPU compositing remain unverified.

The test app's Open Metal Window action starts a native CAMetalLayer
animation using the system default device. It renders two rotating,
alpha-blended triangles directly to the layer's drawable. Verification is
available through:

```bash
app="$HOME/nvd-build/NVDMetal GPU Test.app"
"$app/Contents/MacOS/NVDMetalTest" --native-verify
open -n "$app" --args --native
```

The 360-frame verification passed in 12.01 seconds. Center alpha-blend and
background pixel readbacks passed for every frame. There were 359 received
presentation callbacks at completion, with zero nonzero display timestamps.
Dock PID 495, its helper PID 704, and WindowServer PID 201 remained alive
for more than 17 minutes after reboot.

<details>
<summary>Reproduce the offline sandbox measurement</summary>

Save the C program as `$NVD_BUILD/ioaccel2-research/probe.c`, using
`$HOME/nvd-build` as the default build directory.

```c
#include <CoreFoundation/CoreFoundation.h>
#include <IOKit/IOKitLib.h>
#include <stdio.h>
#include <string.h>

int main(int argc, char **argv) {
    if (argc != 2) return 2;
    const char *leaf;
    if (strcmp(argv[1], "IOSurfaceRoot") == 0) {
        leaf = "IOSurfaceRootUserClient";
    } else if (strcmp(argv[1], "IOPMrootDomain") == 0) {
        leaf = "RootDomainUserClient";
    } else {
        return 2;
    }

    io_service_t service = IOServiceGetMatchingService(
        kIOMainPortDefault, IOServiceMatching(argv[1]));
    if (service == IO_OBJECT_NULL) return 2;
    io_connect_t connection = IO_OBJECT_NULL;
    kern_return_t result = IOServiceOpen(service, mach_task_self(), 0, &connection);
    printf("%s type 0: 0x%08x\n", argv[1], (unsigned int)result);
    if (result == KERN_SUCCESS) IOServiceClose(connection);
    IOObjectRelease(service);

    CFStringRef name = CFStringCreateWithCString(NULL, leaf, kCFStringEncodingASCII);
    while (name) {
        char class_name[128];
        if (CFStringGetCString(name, class_name, sizeof(class_name), kCFStringEncodingASCII)) {
            puts(class_name);
        }
        CFStringRef superclass = IOObjectCopySuperclassForClass(name);
        CFRelease(name);
        name = superclass;
    }
    return result != KERN_SUCCESS;
}
```

```bash
work="${NVD_BUILD:-$HOME/nvd-build}/ioaccel2-research"
xcrun clang -Wall -Wextra -Werror "$work/probe.c" -framework IOKit \
    -framework CoreFoundation -o "$work/probe"
"$work/probe" IOSurfaceRoot
"$work/probe" IOPMrootDomain

base='(version 1) (allow default)'
deny="$base (deny iokit-open)"
for pair in IOSurfaceRoot:IOSurfaceRootUserClient IOPMrootDomain:RootDomainUserClient; do
    provider=${pair%:*}
    leaf=${pair#*:}
    for rule in none deny "class:$provider" "class:$leaf" \
        class:IOUserClient2022 class:IOUserClient class:IOService class:IORegistryEntry \
        class:OSObject class:OSDictionary "prefix:${leaf%Client}" \
        prefix:IOUser prefix:IOSer prefix:IOReg prefix:ZZNVDProbe; do
        case "$rule" in
            none) profile=$base ;;
            deny) profile=$deny ;;
            class:*) profile="$deny (allow iokit-open (iokit-registry-entry-class \"${rule#*:}\"))" ;;
            prefix:*) profile="$deny (allow iokit-open (iokit-registry-entry-class-prefix \"${rule#*:}\"))" ;;
        esac
        rc=0
        output=$(sandbox-exec -p "$profile" "$work/probe" "$provider") || rc=$?
        printf '%s | %s | %s | exit=%s\n' "$provider" "$rule" "${output%%$'\n'*}" "$rc"
    done
done
```

</details>
