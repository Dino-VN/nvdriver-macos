# M5a: Native Metal Plugin Skeleton & Offline MSL -> AIR Harness

Milestone M5a implements the clean-room `NVDMetal.bundle` Objective-C skeleton
(Option A in [docs/METAL-PLUGIN-ABI.md](METAL-PLUGIN-ABI.md): direct `_MTL*`
subclasses, zero `IOAcceleratorFamily2` coupling), a C backend abstraction
with an offline mock GPU backend, and an offline host test harness that also
verifies `Metal.framework`'s in-process MSL -> AIR compiler path without
opening any IOKit accelerator port.

## 1. Architecture & Files

- **Plugin bundle (`userspace/metal/NVDMetal/`):**
  - `Info.plist` — `CFBundleIdentifier = org.nvdriver.NVDMetal`,
    `NSPrincipalClass = NVDMTLDevice`, `CFBundlePackageType = BNDL`.
  - `include/nvd_metal_backend.h` — clean C vtable (`nvd_backend_ops_t`)
    separating Metal Objective-C objects from device info, buffer/texture
    allocation, shader compilation (`NVD_SHADER_IR_STUB` / `AIR` / `SPIRV`),
    command queue creation, and command submission (`BLIT_COPY_BUFFER`,
    `BLIT_FILL_BUFFER`, `COMPUTE_DISPATCH`, `MEMORY_BARRIER`).
  - `include/nvd_mock_backend.h`, `src/nvd_mock_backend.c` — thread-safe
    offline mock backend targeting Turing TU106 (SM 7.5, warp size 32,
    1024 max threads/threadgroup, 48 KiB shared memory). Allocates host
    memory with synthetic 64-bit GPU VAs (`0x0000100000000000`+), executes
    host-side blit copy/fill, validates AIR (`0x0B17C0DE` / `0xDEC04342`)
    and SPIR-V (`0x07230203`) headers, and records all commands and shader
    compiles for test assertions.
  - `src/NVDMTLPrivate.h` — minimal declarations for `Metal.framework`'s
    exported `_MTL*` base classes (verified in `MacOSX.sdk` `Metal.tbd`;
    no superclass ivars accessed).
  - `src/NVDMTLDevice.m` — `NVDMTLDevice : _MTLDevice <MTLDevice>`
    (`initWithAcceleratorPort:`, `initWithBackend:ownsBackend:`,
    `featureProfile`, `llvmVersion`, capability queries, queue/resource/pipeline
    factories).
  - `src/NVDMTLCommandQueue.m` — `NVDMTLCommandQueue : _MTLCommandQueue` and
    `NVDMTLCommandBuffer : _MTLCommandBuffer` (command recording, scheduled and
    completed handlers, backend `submit`).
  - `src/NVDMTLEncoders.m` — `NVDMTLComputeCommandEncoder : _MTLCommandEncoder`
    and `NVDMTLBlitCommandEncoder : _MTLCommandEncoder`.
  - `src/NVDMTLResources.m` — `NVDMTLBuffer : _MTLResource <MTLBuffer>` and
    `NVDMTLTexture : _MTLResource <MTLTexture>`.
  - `src/NVDMTLPipeline.m` — `NVDMTLLibrary : _MTLLibrary`,
    `NVDMTLFunction : _MTLFunction`, and
    `NVDMTLComputePipelineState : _MTLComputePipelineState`.
  - `test/nvd_metal_test.m` — standalone host test binary that `dlopen`s
    `NVDMetal.bundle` and runs all assertions offline.
- **Build script (`tools/build-metal.sh`):**
  - Builds `$HOME/nvd-build/NVDMetal.bundle` (Mach-O x86_64 `MH_BUNDLE`,
    ad-hoc signed with `codesign --force --sign -`) and
    `$HOME/nvd-build/nvd-metal-test`.
  - Never installs into `/Library/GPUBundles` and never invokes `sudo`.

### Runtime ABI Findings During Bring-Up

1. **Explicit `@protocol(MTLDevice)` conformance is required:**
   `_MTLDevice` in `Metal.framework` does not carry `<MTLDevice>` on its own
   runtime protocol list; `NVDMTLDevice` must declare `@interface NVDMTLDevice
   : _MTLDevice <MTLDevice>` so `[NVDMTLDevice conformsToProtocol:@protocol(MTLDevice)]`
   succeeds (asserted by `_MTLAddDevice` in `Metal.framework`).
2. **`featureProfile` and `llvmVersion` are required by `MTLLibraryBuilder`:**
   Calling `-[_MTLDevice newLibraryWithSource:options:error:]` calls
   `_MTLGetMTLCompilerLLVMVersionForDevice`, which invokes `-[device featureProfile]`
   (and `llvmVersion`). Returning `featureProfile = 10002` (macOS GPU Family 2)
   and `llvmVersion = 32023` satisfies `Metal.framework` cleanly.

## 2. Offline MSL -> AIR Compiler Path & Host LLVM Findings

Verified on **macOS 26.7.3 (x86_64)** with **Xcode 26.5 SDK** (without Xcode
Metal Toolchain installed and with IOKit opens denied by Seatbelt):

- **In-process MSL -> AIR works 100% offline without Xcode Metal Toolchain or a GPU:**
  - Calling `[device newLibraryWithSource:msl options:nil error:&err]` on
    `NVDMTLDevice` delegates to `_MTLDevice` -> `MTLLibraryBuilder` ->
    `/System/Library/PrivateFrameworks/GPUCompiler.framework/Versions/32023/Libraries/libGPUCompilerImplLazy.dylib`.
  - Compiling a test compute kernel (`nvd_add_one`) under
    `sandbox-exec -p '(version 1) (allow default) (deny iokit-open)'`
    succeeded and returned `_MTLLibrary` -> `_MTLFunctionInternal`
    (`MTLFunctionTypeKernel`).
  - `[(id)fn bitcodeData]` returned **3248 bytes** starting with
    `0x0B17C0DE` (little-endian `de c0 17 0b`, the standard Apple/LLVM
    bitcode wrapper header around raw LLVM bitcode).
  - `NVDMTLDevice` extracted `bitcodeData` in `newComputePipelineStateWithFunction:error:`,
    passed it to `nvd_backend_ops_t.shader_compile` as `NVD_SHADER_IR_AIR`,
    and validated the wrapper magic in the mock backend.
- **Host LLVM libraries / tools inventory:**
  - `xcrun -sdk macosx metal --version` fails (`missing Metal Toolchain`),
    confirming offline CLI `metal` is absent, while runtime `newLibraryWithSource:`
    works via `GPUCompiler.framework`.
  - No standalone `llvm-config`, `llvm-dis`, `llvm-bcanalyzer`, `opt`,
    `BitReader.h`, or `libLLVM*.dylib` is installed in Xcode, `/usr/local`,
    `/opt`, or `$HOME`.
  - `libGPUCompilerImplLazy.dylib` does not export standard `LLVMParseBitcode*`
    C API symbols.
  - Therefore, to parse AIR bitcode (`0x0B17C0DE` wrapper -> raw LLVM bitcode
    stream) into NIR in M5b, we have two clean MIT/Apache-2.0-with-LLVM-exception
    options:
    1. **Standalone lightweight LLVM bitcode reader in Rust/C** (similar to
       the LLVM bitstream container + module/function/metadata parser needed
       for AIR 2.x/3.x compute shaders), zero external LLVM dependency, fast
       incremental builds, immune to LLVM C++ ABI bloat; OR
    2. **Prebuilt / source-built LLVM 16/17/18 static libs** (`libLLVMBitReader.a`,
       `libLLVMCore.a`, `libLLVMSupport.a`) built into `$HOME/nvd-build/llvm`
       using `LLVMParseBitcodeInContext2` (C API). Note: Apple AIR bitcode
       uses LLVM 16/17-era typed/opaque pointer metadata — verify whether
       upstream LLVM's `BitReader` parses the captured 3248-byte AIR blob
       without Apple-private metadata/attribute errors before committing to
       option 2.

## 3. Verification Commands & Results

1. **Build & ad-hoc sign bundle + test binary:**
   ```sh
   bash tools/build-metal.sh
   ```
   Result: exited `0` with **0 compiler warnings**. `plutil -lint` printed
   `Info.plist: OK`; `codesign --verify --deep --strict` exited `0`
   (`Identifier=org.nvdriver.NVDMetal`, `Format=bundle with Mach-O thin (x86_64)`,
   `flags=0x2(adhoc)`). `otool -L` linked only `Foundation`, `Metal`, `IOKit`,
   `libSystem.B`, `CoreFoundation`, and `libobjc.A`.

2. **Sandboxed offline host test (IOKit opens denied):**
   ```sh
   sandbox-exec -p '(version 1) (allow default) (deny iokit-open)' \
     "$HOME/nvd-build/nvd-metal-test" \
     "$HOME/nvd-build/NVDMetal.bundle/Contents/MacOS/NVDMetal"
   ```
   Result: exited `0`:
   ```text
   ==> [1/7] dlopen /Users/dino/nvd-build/NVDMetal.bundle/Contents/MacOS/NVDMetal
   ==> [2/7] Verify Metal.framework _MTLDevice subclass invariant
   ==> [3/7] Instantiate NVDMTLDevice in offline mock mode (port=IO_OBJECT_NULL)
     device.name = NVIDIA GeForce RTX 2060 (NVDMetal Mock)
     maxThreadsPerThreadgroup = 1024x1024x64, maxThreadgroupMemoryLength = 49152
   ==> [4/7] Allocate buffers, texture, and offline compute pipeline
   ==> [5/7] Encode blit copy + blit fill + compute dispatch and commit
   ==> [6/7] Verify mock backend command and shader records
   ==> [7/7] Offline MSL -> AIR via _MTLDevice newLibraryWithSource:options:error:
     Library=_MTLLibrary, Function=_MTLFunctionInternal, bitcodeData=3248 bytes, magic=0x0b17c0de
   PASS: all NVDMetal bundle, mock backend, and offline MSL->AIR assertions succeeded!
   ```

## 4. Next Steps (M5b)

1. **AIR -> NIR -> NAK compiler integration:**
   - Capture the 3248-byte `nvd_add_one` AIR bitcode blob from `nvd-metal-test`
     and inspect its LLVM bitstream records (strip the 20-byte `0x0B17C0DE`
     wrapper to reach the `BC\xC0\xDE` payload).
   - Implement an AIR compute frontend (`air_to_nir`) feeding Mesa's `libnir.a`
     + `libnak.a` + `libnak_rs.a` (already built in `$HOME/nvd-build/mesa`,
     see [docs/NAK-ON-MACOS.md](NAK-ON-MACOS.md)) using the Turing SM 7.5
     constant-buffer binding layout.
   - Handle `MTLFunctionConstantValues` specialization and `.metallib` archives
     loaded via `newLibraryWithData:error:` / `newLibraryWithURL:error:`.
2. **Real GPU backend (`nvd_rmapi_backend`):**
   - Implement `nvd_backend_ops_t` backed by `librmapi` (kernel `NVDUserClient`),
     `nv_push` command stream emission (Turing compute class `C5C0` + DMA copy
     class `C5B5`), `nil` texture descriptors, and semaphore/fence completion
     tracking.
   - Wire `initWithAcceleratorPort:` to instantiate `nvd_rmapi_backend` when
     `port != IO_OBJECT_NULL` (keeping `IO_OBJECT_NULL` on the mock backend).
