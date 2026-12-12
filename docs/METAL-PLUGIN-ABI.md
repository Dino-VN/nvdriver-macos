# macOS 26 (x86_64) Metal Driver Plugin & Kernel ABI

Research baseline measured on this machine: **macOS 26.7.3 (Build 25G342, Darwin 25.6.0 x86_64)**, Xcode 26.5 SDK.  
All findings below come exclusively from Apple system binaries (`/System/Library/...`), the x86_64h dyld shared cache (`/System/Volumes/Preboot/Cryptexes/OS/System/Library/dyld/dyld_shared_cache_x86_64h`), `/System/Library/KernelCollections/SystemKernelExtensions.kc`, `/System/Library/Sandbox/Profiles/`, and the macOS SDK. Supporting raw dumps (~968 KB total) are in [docs/metal-abi-dumps/](metal-abi-dumps/).

> **Verification methodology:** Standalone Mach-O binaries (`AppleParavirtGPUMetal`, `AppleParavirtGPUMetalIOGPUFamily`, `libMTLIGCCompilerPlugin.dylib`, `MTLCompilerService`, `AppleMetalOpenGLRenderer`) were inspected via `otool -L/-ov/-tV`, `nm -gU`, `plutil -p`, `codesign -dvvv --entitlements -`, and `strings`. Shared-cache images (`Metal.framework`, `IOAccelerator.framework`, `IOGPU.framework`, `AMDMTLBronzeDriver`, `AMDRadeonX6000MTLDriver`, `AppleIntelKBLGraphicsMTLDriver`, `MTLCompiler.framework`, `libsystem_sandbox.dylib`) were inspected via `dyld_info -linked_dylibs/-exports/-imports/-segments` and static Mach-O/ObjC/x86_64 disassembly (`otool -tV`) read directly from the cache files. Kernel kexts were parsed statically from `LC_FILESET_ENTRY` Mach-O images inside `/System/Library/KernelCollections/SystemKernelExtensions.kc` (`kmutil inspect`, `otool -l`, C++ symbol/vtable/dispatch-table extraction via `c++filt`). Unverified inferences are explicitly marked **[inference]**.

---

## 1. Discovery & Bundle Loading

### 1.1 Enumeration & Instantiation Flow (`Metal.framework`)

Verified by static disassembly of `Metal.framework` (`_MTLCopyAllDevices` at `+0x1632`, `_MTLCreateSystemDefaultDevice` at `+0x17A91`, `-[MTLIOAccelServiceGlobalContext init]` at `0x7ff80f64ccda`, bundle loader helper at `0x7ff80f64ca3b`, `-[MTLIOAccelService initWithAcceleratorPort:deviceClass:]` at `0x7ff80f64d3d5`) and `/usr/lib/system/libsystem_sandbox.dylib` (`_gpu_bundle_find_trusted` at `+0x1270`):

1. **Trigger:** `MTLCreateSystemDefaultDevice()` and `MTLCopyAllDevices()` first run a one-time initializer (`0x7ff80f5a2cba`) which initializes `MTLIOAccelServiceGlobalContext` (and checks capture/validation env vars such as `MTL_DEBUG_LAYER`, `METAL_CAPTURE_ENABLED`, `METAL_DEVICE_WRAPPER_TYPE`, `ALLOWED_GPU_IDS`).
2. **IOKit matching:** `-[MTLIOAccelServiceGlobalContext init]` opens `IOMainPort`, creates serial dispatch queue `"com.Metal.DeviceDispatch"`, and calls `IOServiceAddMatchingNotification(port, "IOServicePublish", IOServiceMatching("IOAccelerator"), ...)`. It drains the initial `io_iterator_t` immediately and listens for hot-plug arrivals.
3. **Bundle lookup (`0x7ff80f64ca3b`):** For each matching `IOAccelerator` service:
   - Reads IORegistry property **`MetalPluginName`** (`CFString`, max 255 UTF-8 bytes). **Mandatory** — if missing or non-string, the service is ignored.
   - Calls `_gpu_bundle_find_trusted(pluginName, pathBuf, 1024)` in `libsystem_sandbox.dylib`.
   - `_gpu_bundle_find_trusted` searches exactly two directories in order (`0x7ff84141cc10`):
     1. `/Library/GPUBundles/<MetalPluginName>.bundle`
     2. `/System/Library/Extensions/<MetalPluginName>.bundle`
   - For each directory, it `stat()`s the path (`S_ISDIR`), then calls `rootless_check_trusted_class(path, "KernelExtensionManagement")` (`0x7ff81088f43b`). If that returns untrusted (`1`), it falls back to `_dyld_shared_cache_contains_path(path)` (in `libdyld.dylib`). Under disabled SIP (`Filesystem Protections: disabled`), `rootless_check_trusted_class` treats `/Library/GPUBundles/<name>.bundle` as trusted, allowing out-of-cache third-party bundles to load ahead of `/System/Library/Extensions`.
   - Loads the bundle with `[NSBundle bundleWithPath:]`.
4. **Class resolution (`0x7ff80f64cb32`):**
   - Reads IORegistry property **`MetalPluginClassName`** (`CFString`). If present, resolves `[bundle classNamed:className]`.
   - If absent or `classNamed:` returns `nil`, falls back to `[bundle principalClass]` (`NSPrincipalClass` in the bundle's `Info.plist`).
   - Validates **`[deviceClass isSubclassOfClass:[_MTLDevice class]]`** (`0x7ff80f64cba2` -> `@0x7ff84119e7d8` = `_MTLDevice`). **Note:** `Metal.framework` checks `_MTLDevice`, *not* `MTLIOAccelDevice` — this allows `MTLIOAccelDevice`, `IOGPUMetalDevice`, or a direct `_MTLDevice` subclass.
5. **Device creation (`-[MTLIOAccelService initWithAcceleratorPort:deviceClass:]`):**
   - Queries `IORegistryEntryGetRegistryEntryID(port, &registryID)` and registers `IOGeneralInterest` notifications (for removal / safe eject).
   - Checks `Removable` (under eGPU policy) and `SafeEjectRequested` (skips creation if ejecting).
   - Instantiates **`[[deviceClass alloc] initWithAcceleratorPort:port]`**.
   - Calls `[device _setAcceleratorService:service]` and `_MTLAddDevice(device)` (`0x7ff80f4763b0`, which asserts conformance to `@protocol(MTLDevice)` and `@protocol(MTLDeviceSPI)`).
6. **Default device selection:** `MTLCreateSystemDefaultDevice()` dynamically `dlopen`s `CoreGraphics.framework` and calls `CGSCreateDefaultMetalDevice` if available (to pick the WindowServer display-driving GPU), otherwise falls back to `_deviceArray` (filtered by `GPUSelectionPolicy`: `preferRemovable` / `avoidRemovable` / `ALLOWED_GPU_IDS`).

### 1.2 IORegistry & Info.plist Properties

Observed from `plutil -p` on `Info.plist` of `AMDRadeonX6000.kext`, `AMDRadeonX5000.kext`, `AMDRadeonX4000.kext`, `AppleIntelKBLGraphics.kext`, `AppleParavirtGPU.kext`, `AppleParavirtGPUIOGPUFamily.kext`, plus runtime strings in `SystemKernelExtensions.kc` (`AMDRadeonX6000`, `AppleIntelKBLGraphics`, `AppleParavirtGPU`, `IOAcceleratorFamily2`) and `Metal.framework` / `IOAccelerator.framework`:

| Property | Published where | Mandatory? | Role & Notes |
|---|---|---|---|
| `IOMatchCategory = "IOAccelerator"` | Kext `IOKitPersonalities` (or `AcceleratorProperties` in `AppleParavirtGPU.kext`) | **Yes** | Matches `IOServiceMatching("IOAccelerator")` along with `IOAccelerator` C++ inheritance. |
| `MetalPluginName` | IORegistry on the `IOAccelerator` service (static in Intel/Paravirt plist; set dynamically in C++ by `AMDRadeonX6000`) | **Yes (Metal)** | Bundle basename without `.bundle` (e.g. `"AppleParavirtGPUMetal"`). Passed to `_gpu_bundle_find_trusted`. |
| `MetalPluginClassName` | IORegistry on `IOAccelerator` service (Paravirt plist; AMD C++; omitted by Intel KBL) | Optional if `NSPrincipalClass` set in bundle `Info.plist` | ObjC class name to instantiate via `alloc`/`initWithAcceleratorPort:`. Must subclass `_MTLDevice`. |
| `NSPrincipalClass` | Metal bundle `Contents/Info.plist` (all 5 Apple bundles set it) | Fallback for `MetalPluginClassName` | E.g. `AppleParavirtDevice`, `GFX10_MtlDevice`, `BronzeMtlDevice`, `MTLIGAccelDevice`. |
| `model` | `IOPCIDevice` / `IOAccelerator` service (`AppleParavirtGPU`, `IOAccelerator.framework`, `IOGPU.framework`) | Recommended | Used for device name / diagnostics (`IOAccelDevice` telemetry and `MTLDevice.name`). |
| `built-in`, `AAPL,slot-name`, `IOPCIExpressLinkStatus`, `Removable`, `SafeEjectRequested` | `IOPCIDevice` parent / `IOAccelerator` (`Metal.framework` `MTLIOAccelDevice::updateGPUSelectionProperties`) | Optional | Drives `MTLDevice.location`, `locationNumber`, `isRemovable`, `isLowPower`, `maxTransferRate`, `isBuiltIn`/`isSlotted`. |
| `IOAccelDisplayPipeCapabilities` (`DisplayPipeSupported`, `TransactionsSupported`) | Intel KBL, Paravirt, AMD X6000 (`IOAcceleratorFamily2`) | WindowServer / display pipe only | Enables `IOAccelDisplayPipe` transactional presentation. |
| `MetalStatisticsName` | AMD X6000 C++, Intel KBL C++ (absent in Paravirt) | Optional | Points to counter/statistics metadata (e.g. `GFX10Statistics-*` in AMD bundle Resources). |
| `PerformanceStatistics` | Published dynamically by `IOAccelStatistics2` in `IOAcceleratorFamily2` | Optional (Activity Monitor / diagnostics) | Dictionary of `vramFreeBytes`, utilization, allocations, etc. |
| `GPUConfigurationVariable` / `GPUConfigurationVariables` | AMD X6000 C++ / Intel KBL MTLDriver | Optional | Driver tuning dictionary (vendor-specific). |
| `IOGLBundleName` | Intel KBL plist (`"AppleIntelKBLGraphicsGLDriver"`), AMD X6000 C++ (absent in Paravirt) | OpenGL only | CGL bundle name; note `AppleMetalOpenGLRenderer.bundle` provides GL 4.1 over Metal when used. |
| `IOGLESBundleName` | **Not found** in any x86 macOS 26.7.3 kext or `Metal.framework` | No | Legacy/iOS-only. |
| `IOVARendererID` | AMD (`0x01020000` = `16908288`), Intel KBL (`0x01080020` = `17301536`) | OpenGL / VideoToolbox only | Renderer ID for CGL/VA; absent in `AppleParavirtGPU.kext`. |
| `IODVDBundleName`, `IOGVACodec`, `IOGVAHEVCDecode*`, `IOGVAHEVCEncode*`, `IOGVAH264EncodeCapabilities` | AMD & Intel plists | VideoToolbox only | Hardware video decode/encode capability advertisements; absent in `AppleParavirtGPU.kext`. |
| `GPUCompanionBundles` | AMD & Intel kext top-level `Info.plist` (absent in Paravirt) | Packaging metadata | Lists associated user-space bundles (`*MTLDriver.bundle`, `*GLDriver.bundle`, `*VADriver.bundle`). |
| `IOCFPlugInTypes` (`ACCF0000-0000-0000-0000-000a2789904e` -> `IOAccelerator2D.plugin`) | Intel KBL plist | Legacy 2D accel only | Absent in AMD X6000 and Paravirt. |
| `MetalCoalesce`, `VRAM,totalMB`, `headless` | Intel KBL / AMD C++ | Optional / vendor-specific | Driver tuning and headless/VRAM reporting. |

**Minimal mandatory set for `MTLCreateSystemDefaultDevice()` to load our bundle:** an IOKit service conforming to `IOAccelerator` with `MetalPluginName` (matching `/Library/GPUBundles/<name>.bundle`), plus `MetalPluginClassName` (or `NSPrincipalClass` in the bundle `Info.plist`) naming a subclass of `_MTLDevice`.

---

## 2. User-Space ObjC Class Hierarchy

### 2.1 Base Framework Architecture on x86_64 macOS 26.7.3

Verified via `otool -L`, `dyld_info -linked_dylibs`, and static `__objc_classlist` dumps in [base-framework-objc.json](metal-abi-dumps/base-framework-objc.json) and [vendor-objc-classes.txt](metal-abi-dumps/vendor-objc-classes.txt):

- **`Metal.framework`** (422 ObjC classes) defines TWO layers:
  1. **Abstract/common base layer (`_MTL*`):** `_MTLDevice` (702 inst methods), `_MTLCommandQueue`, `_MTLCommandBuffer`, `_MTLCommandEncoder`, `_MTLParallelRenderCommandEncoder`, `_MTLResource`, `_MTLHeap`, `_MTLFence`, `_MTLLibrary`, `_MTLFunction`, `_MTLComputePipelineState`, `_MTLRenderPipelineState`, `_MTLDepthStencilState`, `_MTLSamplerState`, `_MTLObjectWithLabel`, `MTLFunctionVariant`, etc.
  2. **IOAcceleratorFamily2 glue layer (`MTLIOAccel*`):** `MTLIOAccelDevice : _MTLDevice` (89m), `MTLIOAccelCommandQueue : _MTLCommandQueue` (13m), `MTLIOAccelCommandBuffer : _MTLCommandBuffer` (47m), `MTLIOAccelResource : _MTLResource` (45m), `MTLIOAccelBuffer : MTLIOAccelResource` (23m), `MTLIOAccelTexture : MTLIOAccelResource` (65m), `MTLIOAccelHeap : _MTLHeap` (21m), `MTLIOAccelCommandEncoder : _MTLCommandEncoder` (6m), `MTLIOAccelComputeCommandEncoder` (23m), `MTLIOAccelRenderCommandEncoder` (59m), `MTLIOAccelBlitCommandEncoder` (20m), `MTLIOAccelParallelRenderCommandEncoder` (9m), `MTLIOAccelFence : _MTLFence`, `_MTLIOAccelMTLEvent : IOAccelMTLEvent`, `MTLIOAccelGLDrawable`, `MTLIOAccelIndirectCommandBuffer`, `MTLIOAccelDeviceShmem`, `MTLIOAccelResourcePool`.
- **`IOGPU.framework`** (47 ObjC classes) defines the Apple-Silicon/IOGPUFamily parallel glue layer (`IOGPUMetalDevice : _MTLDevice`, `IOGPUMetalCommandQueue`, `IOGPUMetalCommandBuffer`, `IOGPUMetalBuffer`, `IOGPUMetalTexture`, `IOGPUMetalHeap`, `IOGPUMetal4*`, etc.).
- **Every x86_64 GPU driver on macOS 26.7.3 uses `MTLIOAccel*` (`IOAccelerator.framework`), NOT `IOGPU.framework`:**
  - `AppleParavirtGPUMetal.bundle` (28 classes) -> `MTLIOAccel*` (`IOAccelerator.framework`)
  - `AMDMTLBronzeDriver.bundle` (36 classes) -> `MTLIOAccel*` (`IOAccelerator.framework`)
  - `AMDRadeonX6000MTLDriver.bundle` (59 classes) -> `MTLIOAccel*` (`IOAccelerator.framework`)
  - `AppleIntelKBLGraphicsMTLDriver.bundle` (36 classes) -> `MTLIOAccel*` (`IOAccelerator.framework`)
  - Only `AppleParavirtGPUMetalIOGPUFamily.bundle` (37 classes, paired with ARM-only `AppleParavirtGPUIOGPUFamily.kext` matching `AppleARMIODevice`) uses `IOGPUMetal*`.
- **`MetalTools.framework`** wraps any `_MTLDevice` (via `MTLDebugDevice`, `MTLTelemetryDevice`, `MTLCountersDevice`, `MTLGPUDebugDevice`, etc., controlled by `MTL_DEBUG_LAYER` / `METAL_DEVICE_WRAPPER_TYPE`).

### 2.2 Vendor Class Hierarchy & Common Overridden Selectors

Computed by intersecting overridden selectors across the full vendor-internal inheritance chain of all 4 x86 `MTLIOAccel` bundles (`AppleParavirtGPUMetal`, `AMDMTLBronzeDriver`, `AMDRadeonX6000MTLDriver`, `AppleIntelKBLGraphicsMTLDriver`). Full per-class dumps are in [vendor-objc-methods.json](metal-abi-dumps/vendor-objc-methods.json) and [common-selectors.txt](metal-abi-dumps/common-selectors.txt).

| Role | Common Superclass (x86 / IOGPU) | Vendor Classes (Paravirt / Bronze / X6000 / Intel KBL) | # Common Selectors (all 4 x86) | Core Overridden Selectors (Minimal Set) |
|---|---|---|---|---|
| **Device** | `MTLIOAccelDevice` / `IOGPUMetalDevice` (`: _MTLDevice`) | `AppleParavirtDevice` (71m) / `BronzeMtlDevice` (135m) / `GFX10_MtlDevice -> GFXAAMD_MtlDevice` (179m) / `MTLIGAccelDevice` (173m) | 40 (+ queue & pipeline factory hooks) | `initWithAcceleratorPort:`, `dealloc`, `vendorName`, `familyName`, `productName`, `featureProfile`, `llvmVersion`, `compiler`, `maxThreadsPerThreadgroup`, `maxThreadgroupMemoryLength`, `singleFPConfig`, `halfFPConfig`, `doubleFPConfig`, `isDepth24Stencil8PixelFormatSupported`, `isMagicMipmapSupported`, `supportsSampleCount:`, `supportsDynamicLibraries`, `areProgrammableSamplePositionsSupported`, `minimumTextureBufferAlignmentForPixelFormat:`, `heapBufferSizeAndAlignWithLength:options:`, `heapTextureSizeAndAlignWithDescriptor:`, `newBufferWithLength:options:`, `newBufferWithBytes:length:options:`, `newBufferWithBytesNoCopy:length:options:deallocator:`, `newTextureWithDescriptor:`, `newTextureWithDescriptor:iosurface:plane:`, `copyIOSurfaceSharedTextureProperties:`, `newHeapWithDescriptor:`, `newSamplerStateWithDescriptor:`, `newDepthStencilStateWithDescriptor:`, `tileSizeWithTextureType:pixelFormat:sampleCount:`, `sparseTileSizeWithTextureType:pixelFormat:sampleCount:`, plus **command queue** (`newCommandQueueWithDescriptor:` in Paravirt, or `newCommandQueue` + `newCommandQueueWithMaxCommandBufferCount:` in AMD/Intel) and **pipeline compilation** (`newComputePipelineWithDescriptor:variant[:errorMessage:]` + `newComputeVariantWithCompilerOutput:pipelineStatisticsOutput:` / `newRenderPipelineWithDescriptor:vertexVariant:fragmentVariant[:errorMessage:]`, OR direct override of `newComputePipelineStateWithDescriptor:options:reflection:error:` & `newRenderPipelineStateWithDescriptor:options:reflection:error:`). |
| **CommandQueue** | `MTLIOAccelCommandQueue` / `IOGPUMetalCommandQueue` (`: _MTLCommandQueue`) | `AppleParavirtCommandQueue` (7m) / `BronzeMtlCmdQueue` (9m) / `GFXAAMD_MtlCmdQueue` (9m) / `MTLIGAccelCommandQueue` (20m) | 5 (2 incl. IOGPU) | `commandBuffer`, `commandBufferWithUnretainedReferences` (plus counter hooks `availableCounters`, `getRequestedCounters`, `requestCounters:` on x86). |
| **CommandBuffer** | `MTLIOAccelCommandBuffer` / `IOGPUMetalCommandBuffer` (`: _MTLCommandBuffer`) | `AppleParavirtCommandBuffer` (29m) / `BronzeMtlCmdBuffer` (20m) / `GFX10_MtlCmdBuffer` (30m) / `MTLIGAccelCommandBuffer` (21m) | 7 | `dealloc`, `blitCommandEncoder`, `computeCommandEncoder`, `computeCommandEncoderWithDispatchType:`, `renderCommandEncoderWithDescriptor:`, `parallelRenderCommandEncoderWithDescriptor:`, `resourceStateCommandEncoder`. (Commit/wait/completion/event encoding are inherited from `MTLIOAccelCommandBuffer` if using `IOAcceleratorFamily2`; otherwise override `commit`, `enqueue`, `presentDrawable:`, `encodeSignalEvent:value:`, `encodeWaitForEvent:value:`.) |
| **Buffer** | `MTLIOAccelBuffer` / `IOGPUMetalBuffer` (`: MTLIOAccelResource`) | `AppleParavirtBuffer` (18m) / `BronzeMtlBuffer` (9m) / `GFXAAMD_MtlBuffer` (10m) / `MTLIGAccelBuffer` (13m) | 2 | `newTextureWithDescriptor:offset:bytesPerRow:`, `newTiledTextureWithDescriptor:offset:bytesPerRow:`. (`contents`, `length`, `gpuAddress`, `didModifyRange:` are inherited from `MTLIOAccelBuffer`.) |
| **Texture** | `MTLIOAccelTexture` / `IOGPUMetalTexture` (`: MTLIOAccelResource`) | `AppleParavirtTexture` (25m) / `BronzeMtlTexture` (24m) / `GFX10_MtlTexture` (26m) / `MTLIGAccelTexture` (39m) | 6 | `dealloc`, `getBytes:bytesPerRow:bytesPerImage:fromRegion:mipmapLevel:slice:`, `replaceRegion:mipmapLevel:slice:withBytes:bytesPerRow:bytesPerImage:`, `newTextureViewWithPixelFormat:`, `newTextureViewWithPixelFormat:textureType:levels:slices:`, `newTextureViewWithPixelFormat:textureType:levels:slices:swizzle:`. |
| **Heap** | `MTLIOAccelHeap` / `IOGPUMetalHeap` (`: _MTLHeap`) | `AppleParavirtHeap` (5m) / `BronzeMtlHeap` (6m) / `GFX10_MtlHeap` (8m) / `MTLIGAccelHeap` (4m) | 2 | `newBufferWithLength:options:`, `newTextureWithDescriptor:`. |
| **ComputeCommandEncoder** | `MTLIOAccelComputeCommandEncoder` (AMD/Intel) or `_MTLCommandEncoder` (Paravirt) | `PGSerializerComputeCommandEncoder` (77m) / `BronzeMtlComputeCmdEncoder` (43m) / `GFX10_MtlComputeCmdEncoder` (57m) / `MTLIGAccelComputeCommandEncoder` (58m) | 37 | `dealloc`, `endEncoding`, `dispatchType`, `setComputePipelineState:`, `setBuffer:offset:atIndex:`, `setBufferOffset:atIndex:`, `setBuffers:offsets:withRange:`, `setBytes:length:atIndex:` (+ `attributeStride:` variants), `setTexture:atIndex:`, `setTextures:withRange:`, `setSamplerState:[lodMinClamp:lodMaxClamp:]atIndex:`, `setSamplerStates:...`, `setThreadgroupMemoryLength:atIndex:`, `dispatchThreadgroups:threadsPerThreadgroup:`, `dispatchThreads:threadsPerThreadgroup:`, `dispatchThreadgroupsWithIndirectBuffer:indirectBufferOffset:threadsPerThreadgroup:`, `memoryBarrierWithScope:`, `memoryBarrierWithResources:count:`, `updateFence:`, `waitForFence:`, `useResource:usage:`, `useResources:count:usage:`, `useHeap:`, `useHeaps:count:`, `executeCommandsInBuffer:...`, `sampleCountersInBuffer:...`, `setStageInRegion:...`, `setImageblockWidth:height:`. |
| **BlitCommandEncoder** | `MTLIOAccelBlitCommandEncoder` (AMD/Intel) or `_MTLCommandEncoder` (Paravirt) | `AppleParavirtBlitCommandEncoder -> PGSerializerBlitCommandEncoder` (58m) / `BronzeMtlBlitCmdEncoder` (25m) / `GFX10_MtlBlitCmdEncoder` (27m) / `MTLIGAccelBlitCommandEncoder` (31m) | 18 | `endEncoding`, `copyFromBuffer:...toBuffer:...`, `copyFromBuffer:...toTexture:...` (+ `options:`), `copyFromTexture:...toBuffer:...` (+ `options:`), `copyFromTexture:...toTexture:...`, `fillBuffer:range:value:`, `generateMipmapsForTexture:`, `synchronizeResource:`, `synchronizeTexture:slice:level:`, `updateFence:`, `waitForFence:`, `copyIndirectCommandBuffer:...`, `optimizeIndirectCommandBuffer:...`, `resetCommandsInBuffer:...`, `sampleCountersInBuffer:...`, `resolveCounters:...`. |
| **RenderCommandEncoder** | `MTLIOAccelRenderCommandEncoder` (AMD/Intel) or `_MTLCommandEncoder` (Paravirt) | `PGSerializerRenderCommandEncoder` (170m) / `BronzeMtlRenderCmdEncoder` (144m) / `GFX10_MtlRenderCmdEncoder` (132m) / `MTLIGAccelRenderCommandEncoder` (130m) | 93 | `dealloc`, `endEncoding`, `setRenderPipelineState:`, `setDepthStencilState:`, `setViewport:`, `setViewports:count:`, `setScissorRect:`, `setScissorRects:count:`, `setCullMode:`, `setFrontFacingWinding:`, `setTriangleFillMode:`, `setDepthClipMode:`, `setDepthBias:slopeScale:clamp:`, `setBlendColorRed:green:blue:alpha:`, `setStencilReferenceValue:`, `setStencilFrontReferenceValue:backReferenceValue:`, `setColorStoreAction:atIndex:`, `setDepthStoreAction:`, `setStencilStoreAction:`, vertex/fragment/tile `set*Buffer/Bytes/Texture/SamplerState*`, `drawPrimitives:...`, `drawIndexedPrimitives:...`, `drawPatches:...`, `drawIndexedPatches:...`, `textureBarrier`, `memoryBarrierWithScope:afterStages:beforeStages:`, `updateFence:afterStages:`, `waitForFence:beforeStages:`, `useResource:usage:[stages:]`, `useHeap:[stages:]`, `setVisibilityResultMode:offset:`, `addSplitHandler:`. |
| **ParallelRenderCommandEncoder** | `_MTLParallelRenderCommandEncoder` (Paravirt/AMD) or `MTLIOAccelParallelRenderCommandEncoder` (Intel) | `AppleParavirtParallelRenderCommandEncoder` (15m) / `BronzeMtlParallelRenderCmdEncoder` (12m) / `GFX10_MtlParallelRenderCmdEncoder` (12m) / `MTLIGAccelParallelRenderCommandEncoder` (13m) | 7 | `endEncoding`, `renderCommandEncoder`, `separateCommits`, `setSeparateCommits:`, `setColorStoreAction:atIndex:`, `setDepthStoreAction:`, `setStencilStoreAction:`. |
| **ComputePipelineState** | `_MTLComputePipelineState` | `AppleParavirtComputePipelineState` (9m) / `BronzeMtlComputePipelineState` (18m) / `GFX10_MtlComputePipelineState` (18m) / `MTLIGComputePipelineState` (57m) | 4 | `dealloc`, `maxTotalThreadsPerThreadgroup`, `threadExecutionWidth`, `staticThreadgroupMemoryLength`. |
| **RenderPipelineState** | `_MTLRenderPipelineState` | `AppleParavirtRenderPipelineState` (8m) / `BronzeMtlRenderPipelineState` (12m) / `GFX10_MtlRenderPipelineState` (10m) / `MTLIGRenderPipelineState` (48m) | 3 | `dealloc`, `newVertexShaderDebugInfo`, `newFragmentShaderDebugInfo`. |
| **DepthStencilState** | `_MTLDepthStencilState` | `AppleParavirtDepthStencilState` (4m) / `BronzeMtlDepthStencilState` (1m) / `GFX10_MtlDepthStencilState` (1m) / `MTLIGDepthStencilState` (2m) | 1 | `initWithDevice:depthStencilDescriptor:`. |
| **SamplerState** | `_MTLSamplerState` | `AppleParavirtSamplerState` (4m) / `BronzeMtlSampler` (3m) / `GFX10_MtlSampler` (3m) / `MTLIGSampler` (7m) | 1 | `initWithDevice:samplerDescriptor:`. |

**Key takeaway:** `AppleParavirtGPUMetal` is dramatically smaller than AMD/Intel (only 28 classes, 71 methods on `AppleParavirtDevice`), and proves that **encoders do not even have to subclass `MTLIOAccel*CommandEncoder`** — they can subclass `_MTLCommandEncoder` directly while `Device`, `CommandQueue`, `CommandBuffer`, `Buffer`, `Texture`, and `Heap` subclass `MTLIOAccel*`. Even `MTLIOAccelFence` and `_MTLIOAccelMTLEvent` are provided generically by `Metal.framework` (AMD and Intel do not even subclass `MTLFence`!).

---

## 3. Kernel-Side Contract

### 3.1 `IOAcceleratorFamily2` vs `IOGPUFamily` on x86_64 macOS 26.7.3

Verified via `kmutil inspect -p /System/Library/KernelCollections/SystemKernelExtensions.kc` and `OSBundleLibraries` in `/System/Library/Extensions/*.kext/Contents/Info.plist`:

- Both `com.apple.iokit.IOAcceleratorFamily2` (v487.4.4) and `com.apple.iokit.IOGPUFamily` (v130.16.5) exist in `SystemKernelExtensions.kc` on x86_64.
- **Every x86_64 GPU kext** (`AMDRadeonX4000`, `AMDRadeonX5000`, `AMDRadeonX6000`, `AppleIntelKBLGraphics`, `AppleIntelICLGraphics`, `AppleParavirtGPU`) links **only `IOAcceleratorFamily2.kext`**.
- `AppleParavirtGPUIOGPUFamily.kext` is ARM-only (`IOProviderClass = AppleARMIODevice`) and is **not** present in x86_64 `SystemKernelExtensions.kc`.
- `IOGraphicsFamily.kext` provides the tiny **public** base class `IOAccelerator : public IOService` (`<IOKit/graphics/IOAccelerator.h>` in MacOSX.sdk), which `IOGraphicsAccelerator2` subclasses. Note: `IOAcceleratorFamily2`'s C++ headers are **private** (not in Xcode SDK; no KDK is installed under `/Library/Developer/KDKs`).

### 3.2 Kernel C++ Class Hierarchy (`IOAcceleratorFamily2`)

Extracted from `SystemKernelExtensions.kc` (`__ZTV*` vtables, full summary in [kernel-vtables-summary.txt](metal-abi-dumps/kernel-vtables-summary.txt)):

| Base Class (`IOAcceleratorFamily2`) | Subclassed by Paravirt / AMD / Intel? | Generic (Family-Handled) vs Vendor-Specific Virtual Hooks |
|---|---|---|
| `IOGraphicsAccelerator2 : IOAccelerator` | **Yes** (`AppleParavirtAccelerator` 24v, `AMDGraphicsAccelerator` 48v, `IntelAccelerator` 46v) | **Generic:** `newUserClient` dispatch, task/client/context/queue/device registries, busy locking, power/restart bookkeeping. **Vendor overrides:** `start`/`stop`/`free`, `configureDevice(IOPCIDevice*)`, `teardownDevice(IOPCIDevice*)`, `populateAccelConfig(IOAccelConfig*)`, `getStampMemory(uint32_t*)`, `createKernelGPUTask()`, `createUserGPUTask()`, factory methods: `newEventMachine()`, `newShared()`, `newSharedUserClient()`, `newCommandQueue()`, `newResource()`, `newMemoryMap()`, `newSysMemory()`, `newVidMemory()`, `newDisplayMachine()`, `newDisplayPipe()`, `new2DContext()`, `newSurface()`, `newGLContext()`, `newCLContext()`, `newVideoContext()`. |
| `IOAccelDevice2 : IOUserClient` | Optional — **No** in Paravirt; thin (3–4v) in AMD/Intel | **Generic:** All 10 `sDeviceMethods` (`get_config`, `get_name`, `get_event_machine`, `get_surface_info`, `get_device_info`, `set_api_property`, trace IDs). Vendor only overrides `deviceStart`/`deviceStop` if needed. |
| `IOAccelShared2 : OSObject` | Thin (2v) in Paravirt/AMD; not subclassed in Intel | **Generic:** Per-task resource namespace, shmem pools, MTLEvent/fence allocation, memory accounting. Vendor only overrides `init`/`free` for per-process GPU context/VM state. |
| `IOAccelSharedUserClient2 : IOUserClient` | Thin (1–5v) in Paravirt/AMD/Intel | **Generic:** All 21 `sSharedMethods` (`new_resource`, `delete_resource`, `create_shmem`, `allocate_fence_memory`, `create_mtlevent`, `set_resource_purgeable`, etc.). Vendor overrides `externalMethod` only to add private vendor selectors. |
| `IOAccelCommandQueue : IOAccelSubmitter2 (: IOUserClient)` | **Yes** (Paravirt 3v, AMD 10v, Intel 11v) | **Generic:** All 6 `sCommandQueueMethods`, Mach notification port, completion callbacks, QoS/priority bookkeeping, ring submission plumbing. **Vendor overrides (Paravirt minimal set = 3 methods):** `commandQueueStart()`, `parseSegmentList(IOAccelShared2*, IOAccelSegmentResourceListHeader const*, IOAccelDeviceShmem*)`, `processSegmentKernelCommand(IOAccelSegmentResourceList*, IOAccelKernelCommand const*, IOAccelKernelCommand const*)`. |
| `IOAccelResource2 : OSObject` | **Yes** (Paravirt 16v, AMD 44v, Intel 17v) | **Generic:** Refcounting, IOSurface backing attachment, purgeability, memory-info reporting. **Vendor overrides:** `initialize(IOAccelNewResourceArgs*, uint64_t)`, `prepare()`, `complete()`, `pageon(...)`, `pageoff(...)`, `getLevelOffset(...)`, `addToAperture()` / `removeFromAperture()`, `dirtyBufferRange(...)`. |
| `IOAccelMemoryMap : OSObject` | **Yes** (Paravirt 5v, AMD 10v, Intel 12v) | **Vendor overrides:** `init(...)`, `commitIntoGPUPageTable()`, `releaseFromGPUPageTable()`, `updateGPUPageTable()`, `getGPUVirtualAddress()`. |
| `IOAccelSysMemory` / `IOAccelVidMemory` | Thin (0–3v in Paravirt; 2–7v in AMD) | **Generic:** Wired system memory / VRAM range allocation (`IOAccelRangeAllocator`). **Vendor overrides (`VidMemory`):** `allocPhysical()`, `deallocPhysical()`, `getPhysicalSegment(...)`. |
| `IOAccelEventMachineFast2 : IOAccelEventMachine2` | **Yes** (Paravirt 8v, AMD 14v, Intel 10v) | **Generic:** Stamp ring tracking, event/fence notification dispatch, timeout timers. **Vendor overrides:** `init`, `enableStampInterrupt(int)`, `disableStampInterrupt(int)`, `writeStamp(int, vendevtCommandRec*, uint32_t)`, `prepareBarrier`, `completeBarrier`, `writeBarrierElement`, `eventTimeout(int)`. |
| `IOAccelFIFOChannel2 : IOAccelChannel2` | **Yes** (Paravirt 5–6v, AMD 15v, Intel 6v) | **Generic:** Per-engine FIFO queue & dependency tracking. **Vendor overrides:** `submitBuffer(IOAccelCommandDescriptor*)`, `resetHardwareAndReplay()`, `getHardwareDiagnosisReport(uint32_t*)`, `hasFault()`. |
| `IOAccelSegmentResourceList` | Thin (2–5v) | Parses command buffer resource residency lists (`initWithSharedResourceList`, `prepare`, `complete`). |
| `IOAccelTask` | Thin (2–7v) | Per-process GPU virtual address space (page table root). |
| `IOAccelSurface` / `IOAccelSurfaceMTL` | **Generic** (`IOAccelSurfaceMTL` never subclassed by any vendor!) | **Generic:** WindowServer/CAMetalLayer surface lock/unlock/shape/flush (`IOAccelSurfaceMTL`). |
| `IOAccelDisplayMachine` & `IOAccelDisplayPipe` | **Yes** (for WindowServer display compositing) | **Generic:** `IOAccelDisplayPipeUserClient2`, transaction queue. **Vendor overrides:** `initFramebufferResource`, `validateTransaction`, `submitTransaction`, `isTransactionComplete`, `enableVBLInterrupt`/`disableVBLInterrupt`, `beginTransaction`, `signalTransactionComplete`. |
| `IOAccel2DContext2` | Thin (4–7v) | Legacy/WindowServer 2D `blitCopy` / `blitFill`. |
| `IOAccelGLDrawableUserClient`, `IOAccelMemoryInfoUserClient` | **100% Generic** | Instantiated directly by `IOGraphicsAccelerator2::newUserClient`; never subclassed by vendors. |

### 3.3 User-Client Open Types & External Method Selector Protocol

Decoded from `IOGraphicsAccelerator2::newUserClient` (`0x14ba2eae`, jump table at `0x14ba36bc`) and the `IOExternalMethod` / `IOExternalMethodDispatch` tables in `IOAcceleratorFamily2` (full tables for both `IOAcceleratorFamily2` and `IOGPUFamily` are in [kernel-userclient-selectors.txt](metal-abi-dumps/kernel-userclient-selectors.txt)):

#### `IOServiceOpen(service, task, type, &connect)` Client Types

| `type` | Kernel UserClient Class | Primary Userspace Caller |
|---|---|---|
| `0` | `IOAccelSurface` (`newSurface()`) | WindowServer / CoreDisplay (`IOAccelCreateSurface`) |
| `1` | `IOAccelGLContext2` (`newContext(1)`) | OpenGL (`IOAccelGLContextCreate`) |
| `2` | `IOAccel2DContext2` (`new2DContext()`) | WindowServer 2D blits |
| `3` | `IOAccelCLContext2` (`newContext(3)`) | OpenCL (`IOAccelCLContextCreate`) |
| `4` | `IOAccelDisplayPipeUserClient2` (generic) | CoreDisplay / WindowServer display pipe |
| **`5`** | **`IOAccelDevice2` (`newDevice()`)** | **`MTLIOAccelDevice` (`IOAccelDeviceCreateWithAPIProperty(..., "Metal")`)** |
| **`6`** | **`IOAccelSharedUserClient2` (`newSharedUserClient()`)** | **`MTLIOAccelDevice` (`IOAccelSharedCreate`)** |
| `7` | `IOAccelVideoContext2` (`newContext(7)`) | VideoToolbox (`IOAccelVideoContextCreate`) |
| **`8`** | **`IOAccelCommandQueue` (`newCommandQueue()`)** | **`MTLIOAccelCommandQueue` (`IOAccelCommandQueueCreateWithQoS`)** |
| `9` | `IOAccelGLDrawableUserClient` (generic) | `MTLIOAccelGLDrawable` / `AppleMetalOpenGLRenderer` |
| **`0x20` (32)** | **`IOAccelSurfaceMTL` (generic)** | **`CAMetalLayer` / `QuartzCore` / `SkyLight`** |
| `0x21` (33) | `IOAccelMemoryInfoUserClient` (generic) | `IOAccelMemoryInfo.framework` / Activity Monitor |

#### Key Metal User-Client Selectors (`IOAccelerator.framework` <-> `IOAcceleratorFamily2`)

- **`IOAccelDevice2` (`type = 5`, `IOAccelDevice2::sDeviceMethods`):**
  - `[0] get_config` (out: 64B `IOAccelDeviceConfigData`)
  - `[1] get_name` (out: 64B char name)
  - `[2] get_event_machine` (out: 600B `IOAccelDeviceEventMachineData` — maps shared stamp memory for lock-free user-space completion checks!)
  - `[3] get_surface_info` (in: 1 scalar, out: 24B)
  - `[5] get_next_global_object_id` (out: 8B)
  - `[7] get_device_info` (out: 24B — VRAM/shared/max resource sizes)
  - `[8] get_next_gid_group` (out: 16B)
  - `[9] set_api_property` (in: 16B string, e.g. `"Metal"` — called by `IOAccelDeviceCreateWithAPIProperty`)
- **`IOAccelSharedUserClient2` (`type = 6`, `IOAccelSharedUserClient2::sSharedMethods`):**
  - `[0] new_resource` (in: var `IOAccelNewResourceArgs`, out: var `IOAccelNewResourceReturnData` — creates buffer/texture/IOSurface-backed GPU resource, returns GPU VA, resource ID, CPU map info)
  - `[1] delete_resource` (in: 1 scalar resourceID)
  - `[3] finish_object_event` (in: 2 scalars — wait for resource stamp completion)
  - `[4] set_resource_purgeable` / `[17] set_resources_purgeable`
  - `[5] get_surface_info` / `[6] get_resource_info`
  - `[7] create_shmem` (in: 1 scalar size, out: 16B `IOAccelDeviceShmemData` — allocates command-buffer & segment-list shared memory!) / `[8] destroy_shmem`
  - `[9] get_shared_info` (out: 16B)
  - `[12] allocate_fence_memory` (in: 8B, out: 8B — `MTLFence` backing)
  - `[13] create_mtlevent` (in: 8B, out: 24B `IOAccelCreateMTLEventResult`) / `[14] destroy_mtlevent`
  - `[15] get_memory_data` (out: 48B) / `[19] get_allocated_size` (out: 8B)
- **`IOAccelCommandQueue` (`type = 8`, `IOAccelCommandQueue::sCommandQueueMethods`):**
  - `[0] s_set_notification_port` (async Mach port for command buffer scheduled/completed callbacks)
  - `[1] s_submit_command_buffers` (in: var struct `IOAccelCommandQueueSubmitArgs` containing shmem IDs for kernel commands & segment/resource lists -> kernel calls `parseSegmentList` + `processSegmentKernelCommand` -> `IOAccelFIFOChannel2::submitBuffer` -> GPU writes completion stamp -> `IOAccelEventMachineFast2` fires interrupt -> Mach notification delivered to `IOAccelCommandQueue` dispatch queue!)
  - `[2] s_set_priority_and_background` (in: 12B)
  - `[3] s_get_command_queue_info` (out: 8B)
  - `[4] s_set_quality_of_service` (in: 4B)
  - `[5] s_set_get_info` (in: 1028B, out: 8B)

*(For comparison, `IOGPUFamily` collapses Device + Shared + CommandQueue + Resources + Events + Fences + IOQueues into a single 60-selector `IOGPUDeviceUserClient` — see [kernel-userclient-selectors.txt](metal-abi-dumps/kernel-userclient-selectors.txt#L144-L204).)*

---

## 4. Shader Compilation Path

### 4.1 Apple's Standard AIR -> Vendor Plugin Pipeline on x86_64

Verified from `Metal.framework`, `MTLCompilerService.xpc`, `MTLCompiler.framework` (`Versions/32023` and `32024`), `GPUCompiler.framework`, `libAppleParavirtCompilerPlugin.dylib`, `libMTLIGCCompilerPlugin.dylib`, `AMDShared`, and `AMDRadeonX6000Shared`:

1. **Frontend (MSL -> AIR):** `[device newLibraryWithSource:options:error:]` compiles Metal Shading Language to Apple AIR (LLVM bitcode) via `GPUCompiler.framework` (`libsrc2module.dylib` / `libmetallinker.dylib` / `libLLVM.dylib`), or precompiled `.metallib` archives arrive already containing AIR bitcode. `_MTLFunction` exposes the function's AIR bitcode via `-bitcodeData`, `-bitCodeHash`, `-bitCodeFileSize`, and `-libraryData` (verified in `Metal.framework` `__objc_methlist` of `_MTLFunction` and `_MTLLibrary`).
2. **Backend orchestration (`MTLCompiler` -> `MTLCompilerService.xpc`):**
   - Normally, a vendor's `MTLDevice` implements `-compiler` returning a `MTLCompiler` object created with `-[MTLCompiler initWithTargetData:cacheUUID:pluginPath:device:compilerFlags:]`.
   - `Metal.framework` sends compile requests over XPC to `/System/Library/Frameworks/Metal.framework/Versions/A/XPCServices/MTLCompilerService.xpc` (`com.apple.MTLCompilerService`), passing `llvmVersion` (`32023` or `32024`), `pluginPath`, and `sandboxTokens`.
   - `MTLCompilerService` `dlopen`s `/System/Library/PrivateFrameworks/MTLCompiler.framework/Versions/<llvmVersion>/MTLCompiler` and invokes `MTLCodeGenServiceCreate`, `MTLCodeGenServiceSetPluginPath`, `MTLCodeGenServiceBuildRequest`, `MTLCodeGenServiceDestroy`.
   - Inside `MTLCompiler.framework`, `MTLCodeGenServiceSetPluginPath` (`0x7ffd031db72a`) checks `_dyld_shared_cache_contains_path` and `rootless_check_trusted_class(path, "KernelExtensionManagement")` (rejecting untrusted paths with `"Compiler plugin path %s is not trusted"`), then `dlopen`s the vendor compiler plugin:
     - **Paravirt:** `AppleParavirtGPUMetal.bundle/Contents/Resources/libAppleParavirtCompilerPlugin.dylib`
     - **Intel:** `AppleIntelGraphicsShared.bundle/Contents/MacOS/libMTLIGCCompilerPlugin.dylib` (uses `libigc.dylib`)
     - **AMD:** `AMDShared.bundle/Contents/MacOS/AMDShared` or `AMDRadeonX6000Shared.bundle/Contents/MacOS/AMDRadeonX6000Shared` (uses `libSC.dylib` / `libAMDNTPlugin.dylib`)
3. **Vendor Compiler Plugin C ABI** (verified via `dyld_info -exports` and `otool -tV` on Intel/AMD/Paravirt):
   - `void *MTLCompilerCreate(const void *targetData, size_t targetDataSize, ...)`
   - `void MTLCompilerDelete(void *ctx)`
   - `void MTLCompilerReleaseReply(void *ctx)`
   - **Two build-request entry points:**
     - `MTLCompilerBuildRequestWithOptions(ctx, reqData, reqSize, reqType, llvm::Module *module, const void **outBin, size_t *outBinSize, const void **outRefl, size_t *outReflSize, const void **outExtra, size_t *outExtraSize, const char **outErr)` (Paravirt, AMD — couples to Apple's internal `llvm::Module*` C++ ABI)
     - **`MTLCompilerBuildRequestWithSerializedBitcode(ctx, reqData, reqSize, reqType, const void *bitcode, size_t bitcodeSize, ...)`** (Intel, AMD — receives raw serialized LLVM bitcode bytes instead of an `llvm::Module*`)
   - Newer compilers (Intel `libMTLIGCCompilerPlugin.dylib`, AMD `libAMDNTPlugin.dylib`) also export `AIRNT*` (`AIRNTInit`, `AIRNTEmitPipelineImage`, etc.) for the AIR-NT pipeline compilation model.
4. **Shader & Pipeline Caching** (verified from `Metal.framework` linked dylibs & strings):
   - **Per-process/on-disk FS cache:** `Metal.framework` links `/System/Library/Frameworks/OpenGL.framework/Versions/A/Libraries/libCoreFSCache.dylib` (`fscache_open`, `fscache_element_get_data`) and `libllvm-lmdb.dylib` (`LMDB 0.9.70`, `data.mdb`/`lock.mdb`) under `com.apple.metal` cache directories, keyed by `cacheUUID` (passed into `MTLCompiler`) + shader/descriptor hashes (`MTLFunction`'s `bitCodeHash` + driver function keys).
   - **App-managed archives:** `MTLBinaryArchive` and `MTLPipelineLibrary` serialize/deserialize vendor compiled binaries via `Metal.framework`'s `MTLCompiler` cache hooks.

### 4.2 Critical Sandbox Blocker on `MTLCompilerService.xpc` & Our Recommended Path

Inspection of `/System/Library/Sandbox/Profiles/com.apple.mtlcompilerservice.sb` (lines 55–70) reveals:

```scheme
(allow file-map-executable
    (subpath "/System/Library")
    (subpath "/System/iOSSupport/System/Library"))
(with-filter (system-attribute apple-internal)
    (allow file-read* (subpath "/Library/GPUBundles"))
    (allow file-map-executable
        (subpath "/System/AppleInternal/Library")
        (subpath "/Library/GPUBundles")))
```

**Implication:** Even with SIP disabled, `MTLCompilerService.xpc` is sandboxed and **gates mapping executables from `/Library/GPUBundles` behind `(system-attribute apple-internal)`**. In addition, `MTLCompilerService` is a hardened Apple platform binary (`com.apple.developer.hardened-process = true`).

**Recommended compilation architecture for `nvdriver-macos`:**
- **Do NOT depend on `MTLCompilerService.xpc` for backend SASS codegen.**
- Let `Metal.framework`'s built-in `_MTLDevice` handle MSL -> AIR (`newLibraryWithSource:`) and `.metallib` loading (which uses Apple's own `GPUCompiler.framework` without needing a vendor plugin).
- Override `newComputePipelineStateWithDescriptor:options:reflection:error:` (and `newRenderPipelineStateWithDescriptor:...` + async `completionHandler:` variants) directly in our `NVDMetalDevice` class.
- Extract the raw AIR LLVM bitcode bytes in-process from `id<MTLFunction>` via `[(id)_MTLFunction bitcodeData]` (or `libraryData` + specialization constants — verify exact specialization handling in M5 **[inference: specialized function constants may need either LLVM bitcode patching or Apple's `libmetallinker`/`GPUCompiler`]**), and run our own **AIR -> NIR -> Mesa NAK -> Turing SASS** compiler directly inside `NVDMetal.bundle` (with our own disk cache in `NSTemporaryDirectory()` / user cache dir or via `MTLBinaryArchive`).
- This avoids `com.apple.mtlcompilerservice.sb`, avoids `MTLCompiler.framework` private version churn (`32023` vs `32024`), and gives us full control over reflection metadata, shader caching, and debugging.

---

## 5. Recommendations & Risks

### 5.1 Minimal Path to Milestones

#### Stage 1: `MTLCreateSystemDefaultDevice()` + Headless Compute Kernel
There are **two viable kernel/userspace architectures**; choose intentionally before writing M4/M5:

| Approach | Kernel Base | Userspace Base | Pros | Cons |
|---|---|---|---|---|
| **Option A (Recommended for Stage 1 -> fast bring-up): Public `IOAccelerator` + Direct `_MTLDevice`** | Public `IOAccelerator` (`<IOKit/graphics/IOAccelerator.h>`) + our own `NVDUserClient` (RM API) | Subclass `_MTLDevice`, `_MTLCommandQueue`, `_MTLCommandBuffer`, `_MTLResource`, `_MTLHeap`, `_MTLComputeCommandEncoder` directly (no `MTLIOAccel*`) | **Zero private kernel C++ ABI**; compiles strictly against public macOS SDK; reuses our M2 RM API user-client directly (`librmapi`); immune to `IOAcceleratorFamily2` struct-size/vtable changes across macOS updates; still discovered by `MTLCreateSystemDefaultDevice()` because `Metal.framework` only checks `isSubclassOfClass:[_MTLDevice class]`. | Must implement `_MTLCommandBuffer` commit/completion/event/fence + buffer/texture allocation ourselves (~15–20 extra methods compared to `MTLIOAccel*`); for Stage 2 WindowServer compositing, our `IOAccelerator` kext must ALSO implement `newUserClient` for `type = 0` (`IOAccelSurface`, public in `<IOKit/graphics/IOAccelSurfaceConnect.h>`), `type = 5` (`IOAccelDevice2` `get_config`), and `type = 0x20` (`IOAccelSurfaceMTL`) — OR `CoreDisplay` / `SkyLight` surface hooks. |
| **Option B (Apple-native, mirrors `AppleParavirtGPU`): `IOGraphicsAccelerator2` + `MTLIOAccel*`** | Subclass `IOGraphicsAccelerator2` (`IOAcceleratorFamily2.kext`) | Subclass `MTLIOAccelDevice`, `MTLIOAccelCommandQueue`, `MTLIOAccelCommandBuffer`, `MTLIOAccelBuffer`, `MTLIOAccelTexture`, `MTLIOAccelHeap`, `_MTLCommandEncoder` | `IOAcceleratorFamily2` + `MTLIOAccel*` give `IOAccelSurfaceMTL`, `CAMetalLayer`, `IOSurface` sharing, `IOAccelDisplayPipeUserClient2`, `MTLFence`, `MTLEvent`, `IOAccelGLDrawable` (`AppleMetalOpenGLRenderer`), and `IOAccelMemoryInfo` **for free**. | Requires reverse-engineered private C++ headers matching exact `IOAcceleratorFamily2` vtable slot indices & class instance sizes (`OSMetaClass`) for macOS 26.7.3 — any minor macOS update that inserts a virtual method or field into `IOGraphicsAccelerator2` will panic the kernel until re-extracted. |

**Recommendation:**
1. **Mirror `AppleParavirtGPUMetal`'s structure on the userspace side** (28 classes total — clean, minimal, uses `_MTLCommandEncoder` subclasses rather than heavy `MTLIOAccel*CommandEncoder` subclasses, no AMD/Intel-specific tokenizers or MPS plugins).
2. **Start Stage 1 (compute bring-up) with Option A** (public `IOAccelerator` kext publishing `MetalPluginName = "NVDMetal"` and `MetalPluginClassName = "NVDMetalDevice"`, bundle installed in `/Library/GPUBundles/NVDMetal.bundle`, `NVDMetalDevice : _MTLDevice` talking directly to our M2 `NVDUserClient` / RM API + in-process AIR -> NIR -> NAK -> SASS). Minimal classes needed to run a compute kernel:
   - `NVDMetalDevice : _MTLDevice` (`initWithAcceleratorPort:`, capability/limit queries, `newCommandQueue`, `newBufferWithLength:options:`, `newComputePipelineStateWithDescriptor:options:reflection:error:`)
   - `NVDMetalCommandQueue : _MTLCommandQueue` (`commandBuffer`, `commandBufferWithUnretainedReferences`)
   - `NVDMetalCommandBuffer : _MTLCommandBuffer` (`computeCommandEncoder`, `blitCommandEncoder`, `commit`, `waitUntilCompleted`, completion handler dispatch)
   - `NVDMetalBuffer : _MTLResource` (or `MTLIOAccelBuffer` in Option B) (`contents`, `length`, `gpuAddress`, `didModifyRange:`)
   - `NVDMetalComputePipelineState : _MTLComputePipelineState` (`maxTotalThreadsPerThreadgroup`, `threadExecutionWidth`, `staticThreadgroupMemoryLength`)
   - `NVDMetalComputeCommandEncoder : _MTLCommandEncoder` (`setComputePipelineState:`, `setBuffer:offset:atIndex:`, `setBytes:length:atIndex:`, `setThreadgroupMemoryLength:atIndex:`, `dispatchThreadgroups:threadsPerThreadgroup:`, `dispatchThreads:threadsPerThreadgroup:`, `endEncoding`)
   - `NVDMetalBlitCommandEncoder : _MTLCommandEncoder` (buffer copy/fill/synchronize)
3. **For Stage 2 (WindowServer / `SkyLight` / `QuartzCore` compositing & `AppleMetalOpenGLRenderer`):**
   - Verify whether `SkyLight` + `CoreDisplay` work with Option A by implementing the `IOAccelSurface` (`type 0`) + `IOAccelSurfaceMTL` (`type 0x20`) + `IOAccelDevice2` (`type 5`, `get_config`/`get_name`/`get_device_info`) user-client selectors directly in our `IOAccelerator` kext (documented in Section 3.3 and `<IOKit/graphics/IOAccelSurfaceConnect.h>`), **without** linking `IOAcceleratorFamily2.kext`. Only fall back to Option B (`IOGraphicsAccelerator2` subclassing) if `IOPresentment` / `CoreDisplay` requires internal `IOAcceleratorFamily2` kernel pointers (e.g. `IOAccelDisplayPipe` / `IOSurface` kernel-to-kernel callbacks) that cannot be satisfied from a standalone `IOAccelerator` **[inference — must be tested during M4]**.

### 5.2 Risks & Security Constraints

1. **Private API churn across macOS versions:**
   - `_MTLDevice` / `MTLIOAccelDevice` ivar layouts and SPI selectors change across major macOS versions (note macOS 26 added Metal 4 classes `MTL4*` / `IOGPUMetal4*`). Mitigate by avoiding direct superclass ivar access (use ObjC methods/properties or `object_getInstanceVariable` only when unavoidable) and avoiding `IOAcceleratorFamily2` C++ inheritance in Stage 1.
2. **Code signing & Library Validation (`WindowServer` and Hardened Runtime apps):**
   - Verified via `codesign -dvvv`: `/System/Library/PrivateFrameworks/SkyLight.framework/Versions/A/Resources/WindowServer` is an Apple platform binary (`Platform identifier=26`) with **`flags=0x2000(library-validation)`**.
   - Most Apple system apps and notarized third-party Hardened Runtime apps also enforce Library Validation (`CS_REQUIRE_LV`).
   - `/System/Library/Sandbox/Profiles/com.apple.WindowServer.sb` (line 34) and `/System/Library/Sandbox/Profiles/system.sb` (line 259) **do allow** reading/mapping `/Library/GPUBundles`, so Seatbelt sandbox is *not* a blocker for loading `NVDMetal.bundle` into `WindowServer` or sandboxed apps.
   - However, **AMFI Library Validation will block loading an unsigned or non-Apple-signed `/Library/GPUBundles/NVDMetal.bundle` into `WindowServer` and LV-enforced apps** unless AMFI library validation is disabled at boot (e.g. `amfi_get_out_of_my_way=1` or an OpenCore AMFI patch such as `AMFIPass`). Ad-hoc signing (`codesign -s -`) is still recommended for valid Mach-O code directories.
3. **SIP state on this machine:**
   - Verified via `csrutil status`: Kext Signing, Filesystem Protections, Debugging Restrictions, DTrace Restrictions, NVRAM Protections, and BaseSystem Verification are all **disabled** (`Apple Internal: disabled`).
   - With Filesystem Protections disabled, `_gpu_bundle_find_trusted` accepts `/Library/GPUBundles/NVDMetal.bundle`. Because `Apple Internal: disabled`, `com.apple.mtlcompilerservice.sb` will **still block** `MTLCompilerService.xpc` from loading plugins from `/Library/GPUBundles` — reinforcing our recommendation to compile AIR in-process inside `NVDMetal.bundle`.
4. **AIR bitcode compatibility & specialization:**
   - `_MTLFunction`'s `-bitcodeData` provides Apple AIR (LLVM bitcode, currently LLVM 16/17-era / AIR 2.x–3.x metadata). Function constants (`MTLFunctionConstantValues`) and dynamic/visible function tables require handling AIR specialization/linking before NIR lowering.
5. **Single-GPU development hazard:**
   - Per `AGENTS.md` / `docs/PLAN.md`, the RTX 2060 is the only GPU in this host. Test Stage 1 headless compute first (or on a dedicated APFS dev volume with a `-nvdoff` kill switch) before enabling `WindowServer` compositing.

---

## Appendix: Supporting Dumps

All generated under [docs/metal-abi-dumps/](metal-abi-dumps/) (968 KB total):
- [vendor-objc-classes.txt](metal-abi-dumps/vendor-objc-classes.txt) — Complete ObjC class/superclass/protocol inventory for `AppleParavirtGPUMetal`, `AppleParavirtGPUMetalIOGPUFamily`, `AMDMTLBronzeDriver`, `AMDRadeonX6000MTLDriver`, and `AppleIntelKBLGraphicsMTLDriver`.
- [vendor-objc-methods.json](metal-abi-dumps/vendor-objc-methods.json) — Complete sorted method lists per class for all 5 vendor bundles.
- [base-framework-objc.json](metal-abi-dumps/base-framework-objc.json) — `_MTL*`, `MTLIOAccel*`, `MTLCompiler*`, `IOGPUMetal*`, and `MetalTools` base class method inventories.
- [common-selectors.txt](metal-abi-dumps/common-selectors.txt) — Intersection of overridden ObjC selectors across all 4 x86 `MTLIOAccel` drivers (and all 5 incl. `IOGPU`).
- [kernel-vtables-summary.txt](metal-abi-dumps/kernel-vtables-summary.txt) — C++ vtable overrides for `AppleParavirtGPU`, `AMDRadeonX6000`, `AppleIntelKBLGraphics`, and `IOAcceleratorFamily2` base classes extracted from `SystemKernelExtensions.kc`.
- [kernel-userclient-selectors.txt](metal-abi-dumps/kernel-userclient-selectors.txt) — Complete decoded `IOExternalMethod` / `IOExternalMethodDispatch` selector tables for `IOAcceleratorFamily2` and `IOGPUFamily`.
