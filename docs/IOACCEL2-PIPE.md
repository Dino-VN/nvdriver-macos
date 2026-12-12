# Single-display presentation on 25G342

The experimental NVDAccel2 display pipe accepts one full-screen, unprotected,
untiled BGRA8 IOSurface at offset zero in the Stage 2 framebuffer mode. It
checks both rectangles, resource identity and row bounds twice, first during
validation and again when the family dispatches the prepared transaction.
The CPU copies visible bytes into the active BAR1 aperture. Padding is
preserved. Completion means the write-combining stores have been fenced.
There is no hardware page flip or scanout timestamp. Overlays, scaling,
transaction options and color transforms are rejected.

NVDFramebuffer now accepts two independent VBL registrations on the same
synthetic timer. The second registration leaves the existing deadline intact.
Each callback is rechecked before dispatch. Removal invalidates its opaque
token and waits for delivery on another thread. A self-removing callback can
return normally. Connection notifications use their own slot.

## Apple interface measurements

Measured with `otool -tV` on the 25G342 x86_64 kernel collection fileset
images. Addresses below are unslid. The vtable manifest is
[display-slots.tsv](../kernel/kext/NVDAccel2/IOAcceleratorFamily2_25G342.display-slots.tsv).

- SystemKC IOAcceleratorFamily2 487.4.4 calls validate (slot 276) at
  `0x14bb1134` and perform (277) at `0x14bb1a2a`. Both consume a 32-bit
  IOReturn. Success triggers the boolean completion check (278) at
  `0x14bb1bf3`. The family checks the VBL callback registration result at
  `0x14baf72d`. The registration interface is in SDK IOFramebuffer.h.
- `set_transaction_args` at `0x14bb07da` tests dirty bits for two planes.
  It stores the IOSurface and device-cache resource at `0x14bb08a4` and
  `0x14bb08ad`. Accessors for the surface, ID, dirty mask, options,
  resource and plane options are at `0x14bb15aa`, `0x14bb256a`,
  `0x14bb2574`, `0x14bb257e`, `0x14bb4044` and `0x14bb40ba`.
- `make_flip_transaction` at `0x14bafe70` writes zero origins and binary32
  dimensions. The rectangle getters at `0x14bb405c` and `0x14bb4078` read
  16 bytes at offsets 0x48 and 0x58 from the plane array at transaction
  offset 0x38. Integer comparisons avoid XMM instructions in NVDAccel2.
- BootKC IOSurface 393.5.11 returns the descriptor at `0xffffff8002b8f63c`,
  protection mask at `0xffffff8002b8de32`, tiled flag at
  `0xffffff8002b95a8c` and format and plane metadata in the getter range
  `0xffffff8002b8f714` through `0xffffff8002b8fd6e`. SDK IOMemoryDescriptor.h
  defines mapping ownership and the read-only source mapping option.

## Verification

```sh
export NVD_BUILD="$HOME/nvd-build/pipe-work"
mkdir -p "$NVD_BUILD"
xcrun clang++ -std=c++17 -Wall -Wextra -Werror -fsanitize=address,undefined \
    kernel/kext/NVDFramebuffer/test_display.cpp -o "$NVD_BUILD/test_display"
"$NVD_BUILD/test_display"
bash tools/build-fb-kext.sh --verify
```

The host test passed with and without sanitizers. It exercises two VBL
clients, retirement and stale tokens, all 65,535 supported integer
dimensions, short mappings and row padding. Framebuffer static checks passed
with 373/373 imports and no SIMD, MMX or red-zone findings. Real callback
concurrency, WindowServer transactions and physical scanout remain unverified.

## Discovery and resource ownership

The separate `nvddisplaypipe=1` opt-in leaves the existing offscreen
configuration unchanged by default. With `nvdaccel2=1`, `nvdmetal2=1`,
a ready NVDCore and a Stage 2 NVDFramebuffer on the same PCI device,
the accelerator uses the family's gated requestProbe(1). Late framebuffer
discovery repeats the probe. No installation script sets these flags.

SystemKC 0x14ba27e1 dispatches display-machine start. The code prepares a
single framebuffer resource (type 0x40) and a pipe before registering
either. IOAccelDisplayPipe::init at 0x14bae4ba uses the resource result
immediately. IOAccelDisplayMachine::found_framebuffer at 0x14b73041
stores the pipe result and increments the count without a null check.
The family handles mode notifications. Its display_mode_will_change and
display_mode_did_change test the boolean results of slots 269 and 270.
The initial mode is adopted explicitly when the framebuffer already exists.

[Resource code](../kernel/kext/NVDAccel2/NVDResource.inc) uses the
system-backed IOSurface cache type 0x80, its 0x82 reference and the
family's data buffer type 0xa. Unsupported video allocations fail closed.
The linear cache uses the descriptor at resource +0x80 measured in
newResourceWithIOSurfaceDeviceCache. Slot 62 reports no separate video
allocation. The user aperture stays inaccessible.

For the framebuffer, IOAccelVidMemory::withPhysicalAddress (0x14bbabce)
wraps only the verified active BAR1 subrange. No dynamic VRAM is allocated.
The family stores and releases the video object at resource +0x88.
IOAccelDisplayPipe sets isActive after prepare succeeds. Only then may the
type-4 client open. The family still checks selector 0's entitlement.
[NVDCore](../kernel/kext/NVDCore/NVDScanout.hpp) checks the physical base,
dimensions, pitch and allocation size against its current scanout while
holding the same lock as modesetting. It keeps that lock through the CPU
copy. This may delay other RM work and needs hardware timing measurements.

`python3 tools/check-desktop.py` reads the enable and ready flags, the
WindowServer pipe client and a copy count sampled at the first successful
frame and every 60 frames thereafter. A count is evidence of CPU copies
only. WindowServer's compositor choice is reported separately.

`bash tools/test-accel2.sh` passed 64 bind/unbind cycles and 60 simulated
presentations, including rejected descriptor substitutions, protected
surfaces, changed front-buffer addresses, stale geometry and failed maps.
The host fixtures also passed with `-fsanitize=address,undefined`.
