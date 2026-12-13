# IOSurface Metal texture allocation fix

On macOS 26.7.3 (25G342), QuartzCore and RenderBox call `newTextureWithDescriptor:iosurface:plane:`. Metal.framework also exposes the measured `newTextureWithDescriptor:iosurface:plane:slice:` SPI. The previous NVDMetal implementation rejected `MTLStorageModePrivate`, accepted only public BGRA/RGBA usage bits, rejected sRGB and non-8-bit surface formats, treated every surface as plane zero, and only copied four-byte pixels. Those checks caused CAMetalLayer drawable allocation to return nil for 54x54 BGRA IOSurfaces.

The implementation now keeps an IOSurface staging buffer CPU-visible while reporting the descriptor storage mode, preserves unknown/private usage bits, supports packed and planar IOSurface accessors, validates plane spans and allocation arithmetic, forwards the slice-zero SPI, and logs every rejection or staging allocation failure with the descriptor and surface values. Mesa NIL and C597 validation now carry the Metal pixel format so sRGB, RGBA16Float, packed 10-bit and R8/A8 paths cannot be mistaken for four-byte BGRA.

RMAPI allocation and CPU/DMA mapping failures now populate `nvd_rmapi_backend_last_error`, including status values. No kernel or RMAPI limit was changed. The existing 64 MiB map limit and 256 object/mapping limits remain backend constraints.

Verification on the development host

- `bash tools/build-metal.sh` passed. One existing unused-function warning came from Mesa `mme_fermi_builder.c`.
- `bash tools/build-metal-test-app.sh` passed.
- `nvd-metal-render --offline`, `--offline-iosurface`, `nvd-metal-triangle --offline`, `NVDMetalTest --offline`, `nvd-metal-test`, `nvd-metal-compute --offline`, and `nvd-metal-graphics-compiler` passed.
- The IOSurface render probe passed 36 54x54 BGRA/sRGB descriptors across private, managed and shared storage, usage `0x5`, ShaderWrite, private usage bits, 256-byte row padding, one- and two-plane offsets, slice forwarding, and injected RM system-memory allocation failure/retry.
- `git diff --check -- userspace/metal` passed.

GPU rasterization and WindowServer acceleration were not exercised by offline tests.
