# M5c: In-Process AIR -> NIR -> NAK Compiler & Mesa `nil` Layout in `NVDMetal.bundle`

Milestone M5c factors the M5b Apple AIR -> Mesa NIR -> NAK SM 75 lowering into
a reusable static library (`libnvd_air_compiler.a`), wires it directly into
`NVDMetal.bundle` alongside Mesa 26.3.1's `libnir.a` / `libnak.a` / `libnak_rs.a`
/ `libnil.a`, and adds real Turing TU106 block-linear texture layout computation
via Mesa `nil` (`nil_image_init`). All compilation and layout checks execute
in-process and offline under Seatbelt `(deny iokit-open)`.

## 1. Architecture & Components

### Reusable AIR -> SM 75 SASS Compiler Library (`userspace/air/`)
- `userspace/air/include/nvd_air_compiler.h`: Public C API exposing
  `nvd_air_compile_compute_sm75()` and `nvd_air_compile_result_free()`. Returns
  heap-allocated raw Turing SM 75 SASS bytes, instruction count, hardware GPR
  count, static shared-memory byte length, control barrier count, compiled
  workgroup dimensions, `[[buffer(N)]]` binding bitmask, and an optional NAK IR
  assembly dump.
- `userspace/air/bridge/nvd_air_compiler.c`: Thread-safe (mutex-guarded around
  Mesa NIR/NAK singleton state) implementation of `libnvd_air_compiler.a`,
  targeting Turing TU106 (`sm = 75`, `cls_eng3d = 0xC597`, `cls_compute = 0xC5C0`).
  Reports structured parse and unsupported-opcode/intrinsic errors into `err_buf`.
- `userspace/air/bridge/nvd_air2sass.c`: Refactored CLI wrapper on top of
  `nvd_air_compile_compute_sm75()`.
- `userspace/air/bridge/build.sh`: Builds `$HOME/nvd-build/air/release/libnvd_air.a`,
  `$HOME/nvd-build/air/libnvd_air_compiler.a`, and `$HOME/nvd-build/air/nvd-air2sass`.

### In-Process Shader Compilation & Mesa `nil` Layout (`userspace/metal/NVDMetal/`)
- `include/nvd_nil_layout.h`, `src/nvd_nil_layout.c`: Maps Apple `MTLPixelFormat`
  (RGBA8Unorm/sRGB, BGRA8Unorm/sRGB, R8/RG8, R16/RG16/RGBA16, R32/RG32/RGBA32,
  Depth32Float) and `MTLTextureType` (1D, 2D, 3D, Cube, arrays) to Mesa
  `pipe_format` / `nil_image_dim` and computes Turing TU106 block-linear (or
  pitch-linear) layout via `nil_image_init()` and `nil_gob_type_height()`.
- `include/nvd_metal_backend.h`, `include/nvd_mock_backend.h`,
  `src/nvd_mock_backend.c`:
  - `mock_shader_compile()` invokes `nvd_air_compile_compute_sm75()` whenever
    `req->ir_kind == NVD_SHADER_IR_AIR`, storing the compiled SM 75 SASS bytes
    and hardware metadata (`num_gprs`, `num_instrs`, `num_barriers`,
    `buffer_binding_mask`, `workgroup_size`) on `nvd_shader_t` and recording
    them in `nvd_mock_shader_record_t`. Parse errors or unsupported AIR
    opcodes/intrinsics cleanly fail pipeline creation with an `NSError`.
  - `mock_texture_alloc()` computes and stores the Turing `nil` layout on
    `nvd_texture_t` (exposed via `texture_get_layout`) while retaining a linear
    host backing store for offline `replaceRegion:` / `getBytes:` round-trips.
- `src/NVDMTLPipeline.m`, `src/NVDMTLResources.m`, `src/NVDMTLPrivate.h`:
  - `NVDMTLComputePipelineState` copies and retains the compiled SM 75 SASS
    binary (`sassData`) and exposes `sassSize`, `gprCount`, `instructionCount`,
    `barrierCount`, `bufferBindingMask`, and `smVersion`.
  - `NVDMTLTexture` stores the computed `nvd_nil_layout_t` and exposes
    `nilLayoutValid`, `nilSizeBytes`, `nilAlignBytes`, `nilTileMode`,
    `nilGobHeight`, `nilGobType`, and `allocatedSize` (`size_B`).
- `tools/build-metal.sh`: Builds `libnvd_air.a` + `libnvd_air_compiler.a`,
  compiles `NVDMetal.bundle` with `nvd_nil_layout.c`, statically links Mesa's
  `libnir.a`, `libnak.a`, `libnak_rs.a`, `libnil.a`, and supporting Mesa
  archives into `$HOME/nvd-build/NVDMetal.bundle`, and ad-hoc signs it.

## 2. Verification Commands & Results

All builds and tests ran on **x86_64 macOS 26.7.3 (Xcode 26.5)** with build
outputs under `$HOME/nvd-build` and zero compiler or linker warnings:

1. **Build & sign bundle + test binary:**
   ```sh
   bash tools/build-metal.sh
   ```
   Result: exited `0`. `plutil -lint` printed `Info.plist: OK`.

2. **Code-signature & dynamic dependency check:**
   ```sh
   codesign --verify --deep --strict --verbose=2 "$HOME/nvd-build/NVDMetal.bundle"
   otool -L "$HOME/nvd-build/NVDMetal.bundle/Contents/MacOS/NVDMetal"
   ```
   Result: exited `0` (`valid on disk`, `satisfies its Designated Requirement`).
   Dynamic dependencies are strictly Apple system libraries (`libSystem.B`,
   `libz.1`, `Foundation`, `Metal`, `IOKit`, `CoreFoundation`, `libobjc.A`).

3. **AIR parser unit tests & CLI pipeline verification:**
   ```sh
   bash tools/test-air-pipeline.sh
   ```
   Result: exited `0` — 5/5 Rust unit tests passed; all 4 real MSL kernels
   (`vec_add`, `saxpy`, `int_cond`, `barrier_vec3`) compiled end-to-end through
   `libnvd_air_compiler.a` to SM 75 SASS.

4. **Sandboxed `NVDMetal.bundle` host test (IOKit opens denied):**
   ```sh
   sandbox-exec -p '(version 1) (allow default) (deny iokit-open)' \
     "$HOME/nvd-build/nvd-metal-test" \
     "$HOME/nvd-build/NVDMetal.bundle/Contents/MacOS/NVDMetal"
   ```
   Result: exited `0`:
   ```text
   ==> [7/8] In-process MSL -> AIR -> NIR -> NAK -> SM 75 SASS compilation
     kernel=vec_add: AIR=3520 B (magic=0x0b17c0de) -> sm_75 SASS=272 B, 17 instrs, 24 GPRs, 0 barriers, buffers=0x7
     kernel=saxpy: AIR=3680 B (magic=0x0b17c0de) -> sm_75 SASS=320 B, 20 instrs, 24 GPRs, 0 barriers, buffers=0xf
     corrupt AIR cleanly rejected: AIR parse error: invalid LLVM bitcode magic: expected BC\xC0\xDE, got [ef, be, ad, de]
     unsupported AIR intrinsic cleanly rejected: unsupported AIR intrinsic/call '@air.fast_sin.f32'
   ==> [8/8] Mesa nil Turing (TU106) block-linear texture layout verification
     tex RGBA8Unorm 1920x1080       (1920x1080, mips=1): size_B=8847360, align_B=8192, tile_mode=0x040, gob_type=4, gob_height=8
     tex RGBA8Unorm 256x256 mip     (256x256, mips=9): size_B=352256, align_B=8192, tile_mode=0x040, gob_type=4, gob_height=8
     tex BGRA8Unorm 1280x720        (1280x720, mips=1): size_B=3932160, align_B=8192, tile_mode=0x040, gob_type=4, gob_height=8
     tex R32Float 512x512           (512x512, mips=1): size_B=1048576, align_B=8192, tile_mode=0x040, gob_type=4, gob_height=8
     tex RGBA16Float 512x512        (512x512, mips=1): size_B=2097152, align_B=8192, tile_mode=0x040, gob_type=4, gob_height=8
   PASS: all NVDMetal bundle, in-process SM 75 SASS, and Mesa nil layout assertions succeeded!
   ```
   *(Note: Live RTX 2060 GPU execution of emitted SASS and block-linear texture
   memory transfers remain unverified until the RMAPI backend is wired.)*

## 3. Next Steps (M5d: Turing C5C0 QMD & `nv_push` Command Stream over `librmapi`)

1. **Turing Compute QMD (`NVC5C0_QMDV02_02`) & Constant Buffer 0 Builder:**
   - Upload compiled `NVDMTLComputePipelineState.sassData` into GPU VRAM via
     `librmapi`, populate constant buffer 0 (`8 * b` bytes per `[[buffer(b)]]`),
     and build a Turing QMD (`0xC5C0`) encoding program address, GPR count,
     shared-memory size, barrier count, constant buffer 0 VA/size, and
     dispatch grid/threadgroup dimensions.
2. **`nv_push` Command Stream Backend (`nvd_rmapi_backend`):**
   - Implement `nvd_backend_ops_t` backed by `librmapi` + Mesa's generated
     `nv_push_clc5c0.h` (Turing compute `C5C0`) and `nv_push_clc5b5.h` (Turing
     DMA copy `C5B5`, using `nvd_nil_layout_t` tile/GOB fields for linear <->
     block-linear texture transfers) and semaphore completion signaling.
   - Wire `-[NVDMTLDevice initWithAcceleratorPort:]` to create
     `nvd_rmapi_backend` when `port != IO_OBJECT_NULL`.
3. **Expand AIR Lowering Coverage:**
   - Add loops/`phi` structurization, threadgroup (`addrspace(3)`) shared
     memory, `alloca`, `air.fast_*` math intrinsics, and `nil_image_view_descriptor`
     texture sampling/storage intrinsics.
