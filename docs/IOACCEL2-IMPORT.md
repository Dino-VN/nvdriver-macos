# Queue IOSurface import on 25G342

Type 8 selector `0x109` takes six scalars (RM client, device, new memory
handle, IOSurface ID, allocation bytes, task base address) and no output.
The imported handle belongs to the submitting queue's RM address space.
An IOAccelTask mapping has a separate RM root.

## Apple interface measurements

`nm -m` and `otool -tV` on the x86_64 BootKC IOSurface 393.5.11 fileset
image gave these unslid addresses. [Display pipe](IOACCEL2-PIPE.md)
covers the descriptor, protection and plane getters.

- `IOSurfaceRoot::root()` at `0xffffff8002b99e16` returns a borrowed pointer.
  `lookupSurface(unsigned, task_t)` at `0xffffff8002b9b612` calls
  `userClientForTask`, `find_surface` and `tryRetain`. A successful lookup
  owns one reference balanced by `IOSurface::release() const`
  at `0xffffff8002b8d4da`.
- `find_surface` at `0xffffff8002b9b4b8` accepts the owner, a client that
  knows the surface or a flag-based exception. Visibility alone does
  not prove write access.
- `getAllocSize()` at `0xffffff8002b8d384` returns 64 bits. For packed
  surfaces `getPlaneSize(0)` returns that same size at `0xffffff8002b8f99e`.
  `getSliceCount()` at `0xffffff8002b94d32` returns a 32-bit count.
- `prohibitsUseCount()` at `0xffffff8002b8f702` tests the restriction
  checked by `increment_use_count()` and `decrement_use_count()` at
  `0xffffff8002b9004e` and `0xffffff8002b90156`. The decrement path can
  call `notifySurface` at `0xffffff8002b9023c`.

## Lifetime and permission checks

[NVDAccel2](../kernel/kext/NVDAccel2/NVDSurfaceImport.inc) checks the
current task and restricts imports to complete, page-aligned allocations
up to 64 MiB of unprotected, untiled, single-slice packed BGRA or RGBA.
Pitch must be a multiple of 128 bytes. The SDK's
`IOMemoryDescriptor::withAddressRange` and `prepare(kIODirectionInOut)`
wire the caller's range for the duration of the platform call. XNU
`iokit/Kernel/IOMemoryDescriptor.cpp` requests read and write access
for that direction.

NVDCore serializes preparation of the shared descriptor. Both descriptors
must cover the same complete physical pages in order, checked by
[NVDBackingPages.hpp](../kernel/kext/NVDCore/NVDBackingPages.hpp).
DMA uses the IOSurface descriptor. A separate retained lease keeps the
surface reference and use count until the final DMA pin drops. The lease
reserves a thread call up front to release both outside the lock, following
the SDK's `kern/thread_call.h` callback ownership rules.

## Offline verification

```sh
export NVD_BUILD="$HOME/nvd-build/surface-import"
bash tools/build-accel2-kext.sh --verify
xcrun clang++ -std=c++17 -O2 -Wall -Wextra -Werror -fsanitize=address,undefined \
    kernel/kext/NVDAccel2/test/NVDSurfaceImportTest.cpp -o "$NVD_BUILD/import_test"
"$NVD_BUILD/import_test"
```

Static checks passed with 742/742 symbols resolved, matching libraries
and vtables, and no SIMD, MMX or red-zone findings. All 116 host cases
passed, including delayed cleanup, failed allocation, denied writes,
substituted pages, invalid layouts and asynchronous request rejection.
Real task mappings, callback timing and GPU access remain unverified.

## Queue mapping and GPU probe

The RM client charges imports against its 64 MiB system-memory budget.
Only a whole allocation may be mapped, once at a time. Imported handles
cannot be CPU-mapped by RM, shared, duplicated or used as channel backing.
The queue sets read-only GPU PTEs. A failed publication keeps the pin until
the GPU root can be retired. Both queue tests passed in
`cargo test --manifest-path kernel/nv-xnu/Cargo.toml queue_import`.

NVDMetal imports eligible explicit shader-read sources. It locks each
source ID once, in ascending order, through the synchronous submission.
Render targets remain staged to avoid publishing a rejected frame.
The sandboxed `nvd-metal-render --offline-iosurface` test covered an 8192-byte
mock import with 384-byte pitch, release, shared aliases and changing content.
On the older loaded driver `nvd-metal-render --accel2` reported
`LIVE staged fallback`. Real direct sampling and the new callbacks still
require a boot with the matching kexts.

## Direct sampling on the recovery boot, 2026-12-12

After late level 9 staging on 25G342, one run of
`"$HOME/nvd-build/nvd-metal-render" --accel2 /Library/GPUBundles/NVDMetal.bundle/Contents/MacOS/NVDMetal`
exited 0 with seven PASS lines. The eligible 384-byte-pitch, 8192-byte
source reported `LIVE direct sampler input`. Writable targets stayed staged.
The mixed direct and staged sources produced correct pixels for both changing
frames with 28 clipped strips. The invalid alias and over-budget cases did
not publish. This verifies the tested queue path only. WindowServer did not
open a queue or pipe during the observations.

The probe and installed plugin hashes matched the earlier fallback run.
See `$HOME/nvd-build/desktop-direct.Axtonn/{gpu.log,test.sha256}`.
