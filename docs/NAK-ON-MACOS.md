# NAK on Intel macOS

Mesa 26.3.1 builds the SPIR-V frontend (`libvtn`), full NIR, NAK's C and Rust
archives, nil, and the generated NVIDIA class and push headers on x86_64 macOS
26.7.3 with Xcode 26.5. The standalone Meson option gates the compiler libraries
independently of NVK's runtime and DRM winsys. The build uses Xcode's libclang
for Rust bindings with Mesa's LLVM backend disabled. The Mesa pin, patch, and
configure and build commands are in [the Mesa build README](../userspace/mesa/README.md).

## CLI and fixture commands

`nvd-shaderc INPUT.spv OUTPUT.sass [ENTRY_POINT]` takes little-endian SPIR-V
for a compute entry point named `main` by default. It translates with
`spirv_to_nir`, inlines functions, runs NAK preprocessing, lowers bindings
and I/O, then calls `nak_compile_shader` for Turing SM 75. It writes the raw
instruction bytes to the output file, NAK's final instruction IR to stdout,
and binary and workgroup metadata to stderr.

The CLI uses a local binding convention for offline tests. Set 0 binding
`b` occupies bytes `8*b` through `8*b+7` of constant buffer 0. An SSBO entry
holds its 64-bit GPU address. A formatted 2D storage image entry holds a 32-bit
Turing image handle in the low word. The supported descriptor operations are
direct SSBO access and `imageLoad` and `imageStore` on these storage images.
Dispatch, resource setup, and execution on the RTX 2060 remain unverified.

The release build of glslang 16.7.0 for macOS includes an x86_64 slice. With
`NVD_PROJECT` and `NVD_BUILD` from the build README, run the fixtures on the CPU
under a sandbox that denies network and IOKit opens.

```sh
mkdir -p "$NVD_BUILD/glslang" "$NVD_BUILD/shaders"
curl -fsSL \
  https://github.com/KhronosGroup/glslang/releases/download/16.7.0/glslang-16.7.0-macos-universal-release.tar.gz \
  -o "$NVD_BUILD/glslang/glslang-16.7.0.tar.gz"
tar -xzf "$NVD_BUILD/glslang/glslang-16.7.0.tar.gz" -C "$NVD_BUILD/glslang"

nvd_cli="$NVD_BUILD/mesa/src/nouveau/nvd-shaderc/nvd-shaderc"
nvd_shaders="$NVD_BUILD/shaders"
nvd_sandbox='(version 1) (allow default) (deny network*) (deny iokit-open)'
(
  set -e
  for nvd_name in store shared-loop image-copy; do
    "$NVD_BUILD/glslang/bin/glslang" -V --target-env vulkan1.2 --spirv-val \
      -o "$nvd_shaders/$nvd_name.spv" \
      "$NVD_PROJECT/userspace/tools/nvd-shaderc/shaders/$nvd_name.comp"
    /usr/bin/sandbox-exec -p "$nvd_sandbox" "$nvd_cli" \
      "$nvd_shaders/$nvd_name.spv" "$nvd_shaders/$nvd_name.sass" \
      > "$nvd_shaders/$nvd_name.nak"
  done
)

/usr/bin/sandbox-exec -p "$nvd_sandbox" "$NVD_BUILD/mesa/src/compiler/spirv/spirv2nir" \
  -s cs -e main "$nvd_shaders/store.spv" > "$nvd_shaders/store.nir"
stat -f '%N %z' "$nvd_shaders/store.sass" "$nvd_shaders/shared-loop.sass" \
  "$nvd_shaders/image-copy.sass"
```

## Verification on x86_64 macOS

`meson compile -C "$NVD_BUILD/mesa" -j 8 nvd-shaderc spirv2nir` exited 0 and
produced `libnir.a`, `libvtn.a`, `libnak.a`, `libnak_rs.a`, and `libnil.a`.
`file "$nvd_cli"` identified a Mach-O x86_64 executable and `otool -L "$nvd_cli"`
listed only `/usr/lib/libSystem.B.dylib`. The linker warned that it ignored
duplicate `-lSystem` and `-lz` entries.

All three glslang and sandboxed CLI runs exited 0. The binary lengths matched
the metadata. The shared-memory fixture uses two warps so its barriers
synchronize lanes across warps.

| Fixture | SASS bytes | Workgroup | Shared bytes | Instructions in the NAK dump |
| --- | ---: | --- | ---: | --- |
| `store` | 80 | 1×1×1 | 0 | `st.global.a64.strong.gpu.b32` |
| `shared-loop` | 528 | 64×1×1 | 256 | `st.shared`, `ld.shared`, `bra`, two `bar.sync` |
| `image-copy` | 208 | 8×8×1 | 0 | `suld.p.rgba.2d.strong.gpu`, `sust.p.rgba.2d.strong.gpu` |

```text
sm_75, 528 bytes, 33 instructions, 24 GPRs, workgroup 64x1x1, 256 B shared, 1 control barriers
                st.shared.strong.cta.b32 [r0.x4+rZ] r2           // delay=1 wt=000001 rd:0
                bar.sync                                         // delay=5 yld
      r3      = ld.shared.strong.cta.b32 [r3.x4+rZ], pT          // delay=1 wr:0
```

The shared-loop entry uses one barrier ID at two instruction sites.
`spirv2nir -s cs -e main store.spv` emitted NIR with `workgroup_size: 1, 1, 1`
and a `store_deref` of `0x2a`. Picking a custom entry point also succeeded.
An absent entry point and a file shorter than the SPIR-V header both returned
nonzero and left the requested binary path absent.

## AIR frontend

Start with a small compute shader compiled to AIR with
`xcrun -sdk macosx metal -c sample.metal -o sample.air`. On this host,
`xcrun -sdk macosx metal --version` reported that the Xcode Metal Toolchain
component was missing. AIR parsing and lowering are unverified.
[Apple's Metal command-line guide](https://developer.apple.com/documentation/metal/building-a-shader-library-by-precompiling-source-files)

Use LLVM BitReader, Core, and Support to parse the bitcode into an
`llvm::Module` via `llvm::parseBitcodeFile` or the equivalent C API.
Check Apple toolchain compatibility on captured AIR before choosing an LLVM
version. Inspect the data layout, address spaces, entry-point and argument
metadata, and AIR intrinsics. A direct frontend must map those semantics to
NIR SSA and control flow, resource and threadgroup I/O, system values, and
barriers. Pass the resulting compute NIR through NAK with the Metal driver's
resource layout. [LLVM bitcode format](https://llvm.org/docs/BitCodeFormat.html)

Mesa's CLC path provides a SPIR-V bridge for OpenCL. In
`src/compiler/clc/clc_helpers.cpp`, `clc_spir_to_spirv` parses OpenCL SPIR
bitcode. In this tag the wrapper passes null options to `llvm_mod_to_spirv`,
which reads them. The OpenCL C path passes populated options and uses
Khronos `LLVMSPIRVLib` or the LLVM SPIR-V target.
`src/compiler/clc/nir_load_libclc.c` imports the resulting SPIR-V through
`spirv_to_nir`. Mesa 26.3.1 has no general LLVM IR to NIR frontend in these
paths. An AIR experiment through the translator would first need to map AIR
intrinsics, metadata, and address spaces to the translator's execution
environment. [Mesa CLC source](https://gitlab.freedesktop.org/mesa/mesa/-/tree/mesa-26.3.1/src/compiler/clc) ·
[SPIRV-LLVM-Translator](https://github.com/KhronosGroup/SPIRV-LLVM-Translator)
