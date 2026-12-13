/* SPDX-License-Identifier: MIT
 *
 * NVDMTLDevice: subclass of Metal.framework's _MTLDevice (Option A in
 * docs/METAL-PLUGIN-ABI.md).
 */

#import "NVDMTLPrivate.h"
#import "NVDMTLMetal3.h"
#import <objc/runtime.h>
#include "nvd_mock_backend.h"
#include "nvd_pcie_rate.h"
#include "nvd_rmapi_backend.h"

#include <string.h>

static NSError *
nvdMakeError(NSInteger code, NSString *message)
{
    return [NSError errorWithDomain:@"org.nvdriver.NVDMetal"
                               code:code
                           userInfo:@{ NSLocalizedDescriptionKey : message ?: @"NVDMetal error" }];
}

// IOPCIFamilyDefinitions.h publishes these numbers on the PCI service.
// Read registry metadata only. Do not open the GPU or read configuration space.
static uint32_t nvdLinkNumber(io_registry_entry_t entry, CFStringRef key)
{
    CFTypeRef value = IORegistryEntryCreateCFProperty(entry, key, kCFAllocatorDefault, 0);
    if (!value) return 0;
    int64_t number = 0;
    BOOL valid = CFGetTypeID(value) == CFNumberGetTypeID() &&
        CFNumberGetValue((CFNumberRef)value, kCFNumberSInt64Type, &number);
    CFRelease(value);
    return valid && number > 0 && number <= UINT32_MAX ? (uint32_t)number : 0;
}

static uint64_t nvdTransferRate(io_service_t accelerator)
{
    io_registry_entry_t gpu = IO_OBJECT_NULL, parent = IO_OBJECT_NULL;
    if (!accelerator || IORegistryEntryGetParentEntry(accelerator, kIOServicePlane, &gpu) != KERN_SUCCESS)
        return 0;
    uint32_t capability = nvdLinkNumber(gpu, CFSTR("IOPCIExpressLinkCapabilities"));
    uint32_t status = nvdLinkNumber(gpu, CFSTR("IOPCIExpressLinkStatus"));
    uint32_t bridge = 0;
    if (IORegistryEntryGetParentEntry(gpu, kIOServicePlane, &parent) == KERN_SUCCESS) {
        bridge = nvdLinkNumber(parent, CFSTR("IOPCIExpressLinkCapabilities"));
        IOObjectRelease(parent);
    }
    IOObjectRelease(gpu);
    return nvd_pcie_max_rate(capability, bridge, status);
}

@implementation NVDMTLDevice {
    nvd_backend_t *_backend;
    NVDMTLSubmissionChannel *_submissionChannel;
    BOOL _ownsBackend;
    nvd_device_info_t _info;
    io_service_t _acceleratorPort;
    uint64_t _registryID;
    uint64_t _maxTransferRate;
    __weak id _deviceWrapper;
}

@synthesize backend = _backend;

+ (void)load
{
    // MTLAddDevice tests the canonical Metal.framework protocol identity.
    // See docs/METAL-PLUGIN-ABI.md, System-device discovery.
    Protocol *deviceSPI = objc_getProtocol("MTLDeviceSPI");
    if (deviceSPI)
        class_addProtocol(self, deviceSPI);
}

// Metal.framework's MTLIOAccelService records the service object on the
// vendor device during system-device registration. NVDMetal owns the
// accelerator transport directly, so the registration hook is intentionally
// metadata-only.
- (void)_setAcceleratorService:(id)service
{
    (void)service;
}

// Metal.framework (25G342): MTLCopyDeviceForRegistryID asks the service's
// weakDevice for _deviceWrapper. _MTLDevice returns nil, losing the key
// VFX uses to retain its resource manager (VFX 203.100.3 +0x1652af).
// Match MTLIOAccelDevice's weak link and resolve the outermost wrapper.
- (void)_setDeviceWrapper:(id)wrapper
{
    _deviceWrapper = wrapper;
}

- (id)_deviceWrapper
{
    id wrapper = _deviceWrapper;
    return wrapper && wrapper != self ? [wrapper _deviceWrapper] : self;
}

+ (nullable instancetype)newOfflineMockDevice
{
    nvd_backend_t *mock = nvd_mock_backend_create();
    if (!mock)
        return nil;
    return [[self alloc] initWithBackend:mock ownsBackend:YES];
}

+ (nullable instancetype)newOfflineRmapiDevice
{
    nvd_backend_t *rmapi = nvd_rmapi_backend_create_mock();
    if (!rmapi)
        return nil;
    return [[self alloc] initWithBackend:rmapi ownsBackend:YES];
}

/* Every failure path must run [super init] before returning nil. Under ARC a
 * nil return releases self, which runs -[_MTLDevice dealloc]; on an object that
 * never ran -[_MTLDevice init] that dealloc calls dispatch_release(NULL) and
 * crashes. Measured on hardware 2026-12-09: WindowServer crash-looped in
 * -[NVDMTLDevice initWithAcceleratorPort:] -> dealloc -> dispatch_release
 * (/Library/Logs/DiagnosticReports/WindowServer-2026-12-09-011827.ips). */
- (nullable instancetype)initWithBackend:(nvd_backend_t *)backend
                             ownsBackend:(BOOL)ownsBackend
{
    self = [super init];
    if (!self) {
        if (backend && ownsBackend && backend->ops && backend->ops->destroy)
            backend->ops->destroy(backend);
        return nil;
    }
    if (!backend || !backend->ops)
        return nil;

    _backend = backend;
    _ownsBackend = ownsBackend;
    _acceleratorPort = IO_OBJECT_NULL;
    _registryID = 0x4E56443032303630ULL; /* "NVD02060" synthetic ID for offline mode */
    memset(&_info, 0, sizeof(_info));
    _backend->ops->get_device_info(_backend, &_info);
    return self;
}

- (nullable instancetype)initWithAcceleratorPort:(io_service_t)port
{
    if (port == IO_OBJECT_NULL) {
        /* Backend may be NULL; initWithBackend: still runs [super init]. */
        return [self initWithBackend:nvd_mock_backend_create() ownsBackend:YES];
    }

    nvd_backend_t *backend = IOObjectConformsTo(port, "NVDAccel2")
        ? nvd_rmapi_backend_create_accelerator(port)
        : nvd_rmapi_backend_create_live();
    self = [self initWithBackend:backend ownsBackend:YES];
    if (self) {
        IOObjectRetain(port);
        _acceleratorPort = port;
        _maxTransferRate = nvdTransferRate(port);
        uint64_t regID = 0;
        if (IORegistryEntryGetRegistryEntryID(port, &regID) == KERN_SUCCESS && regID != 0) {
            _registryID = regID;
        }
    }
    return self;
}

- (void)dealloc
{
    _submissionChannel = nil;
    if (_backend && _ownsBackend && _backend->ops && _backend->ops->destroy) {
        _backend->ops->destroy(_backend);
    }
    _backend = NULL;
    if (_acceleratorPort != IO_OBJECT_NULL) {
        IOObjectRelease(_acceleratorPort);
        _acceleratorPort = IO_OBJECT_NULL;
    }
}

#pragma mark - Device Identity & Capabilities

- (NSString *)name
{
    return [NSString stringWithUTF8String:_info.name[0] ? _info.name : "NVDMetal Device"];
}

- (NSString *)vendorName
{
    return [NSString stringWithUTF8String:_info.vendor[0] ? _info.vendor : "NVIDIA"];
}

- (NSString *)familyName
{
    return [NSString stringWithUTF8String:_info.family[0] ? _info.family : "Turing TU106"];
}

- (NSString *)productName
{
    return self.name;
}

- (NSUInteger)featureProfile
{
    /* macOS GPU Family 2 profile (matches MTLGPUFamilyMac2). */
    return 10002;
}

- (NSUInteger)llvmVersion
{
    /* Matches /System/Library/PrivateFrameworks/GPUCompiler.framework/Versions/32023. */
    return 32023;
}

// _MTLDevice's acceleratorPort SPI is I16@0:8 and its default returns zero.
// QuartzCore/IOAccel callers need the retained service used by this device.
- (io_service_t)acceleratorPort
{
    return _acceleratorPort;
}

- (uint64_t)registryID
{
    return _registryID;
}

- (MTLSize)maxThreadsPerThreadgroup
{
    NSUInteger m = _info.max_threads_per_threadgroup ? _info.max_threads_per_threadgroup : 1024;
    // SM75 per-axis limits, also reported by NVMTLDevice.mm::maxThreadsPerThreadgroup.
    return MTLSizeMake(m, m, 64);
}

- (NSUInteger)maxThreadgroupMemoryLength
{
    return _info.max_threadgroup_memory_bytes ? _info.max_threadgroup_memory_bytes : (48 * 1024);
}

// SDK MTLDevice.h: uint64_t, bytes per second. Unknown links and offline
// devices report zero rather than advertising fabricated bandwidth.
- (uint64_t)maxTransferRate
{
    return _maxTransferRate;
}

// SDK MTLDevice.h: peer group & physical location queries (SkyLight
// CompositorMetal::new_compositor calls peerGroupID on discrete GPUs).
- (uint64_t)peerGroupID { return 0; }
- (uint32_t)peerIndex { return 0; }
- (uint32_t)peerCount { return 0; }
- (MTLDeviceLocation)location { return MTLDeviceLocationSlot; }
- (NSUInteger)locationNumber { return 0; }

- (NSUInteger)maxBufferLength
{
    return _info.max_buffer_length ? (NSUInteger)_info.max_buffer_length : (256ULL * 1024 * 1024);
}

// SkyLight 25G342 queries these IOAccel SPI limits during compositor init.
// _MTLDevice's unpopulated capability table otherwise returns zero. Match
// NVDMTLTexture::initWithBuffer's existing 2D extent validation.
- (NSUInteger)maxTextureWidth2D { return 16384; }
- (NSUInteger)maxTextureHeight2D { return 16384; }

- (uint64_t)recommendedMaxWorkingSetSize
{
    return _info.vram_bytes ? _info.vram_bytes : (6ULL * 1024 * 1024 * 1024);
}

// CoreImage also queries MTLIOAccelDevice's dedicatedMemorySize byte count.
- (NSUInteger)dedicatedMemorySize
{
    return (NSUInteger)_info.vram_bytes;
}

// MTLIOAccelDevice's sharedMemorySize SPI returns a byte count (Q16@0:8).
// CoreImage uses it when creating a device context. Shared buffers in this
// backend use host system memory, whose physical capacity is reported here.
- (NSUInteger)sharedMemorySize
{
    return (NSUInteger)NSProcessInfo.processInfo.physicalMemory;
}

// Metal 487.4.4 MTLIOAccelDevice declares c16@0:8. SkyLight's
// CompositorMetal::new_compositor queries this at login (25G342 crash report
// WindowServer-2026-12-11-170543.ips). Our queues have fixed priority and
// reject priority changes, so the device must report no priority bands.
- (BOOL)supportPriorityBand
{
    return NO;
}

- (BOOL)hasUnifiedMemory
{
    return _info.has_unified_memory ? YES : NO;
}

- (BOOL)isLowPower
{
    return NO;
}

- (BOOL)isHeadless
{
    return (_acceleratorPort == IO_OBJECT_NULL) ? YES : NO;
}

- (BOOL)isRemovable
{
    return NO;
}

- (BOOL)supportsFamily:(MTLGPUFamily)gpuFamily
{
    // Desktop compatibility profile for TU106. See Metal/MTLDevice.h and
    // NVMTLDevice.mm::supportsFamily:. Optional features are queried below.
    switch (gpuFamily) {
    case MTLGPUFamilyCommon1:
    case MTLGPUFamilyCommon2:
    case MTLGPUFamilyCommon3:
    case MTLGPUFamilyMac1:
    case MTLGPUFamilyMac2:
    case MTLGPUFamilyMetal3:
        return YES;
    default:
        return NO;
    }
}

- (BOOL)supportsFeatureSet:(MTLFeatureSet)featureSet
{
    switch (featureSet) {
    case MTLFeatureSet_macOS_GPUFamily1_v1:
    case MTLFeatureSet_macOS_GPUFamily1_v2:
    case MTLFeatureSet_macOS_GPUFamily1_v3:
    case MTLFeatureSet_macOS_GPUFamily1_v4:
    case MTLFeatureSet_macOS_GPUFamily2_v1:
        return YES;
    default:
        return NO;
    }
}

// NVMTLDevice.mm::supportsSampleCount: and nvd_nil_layout.c support these
// TU106 texture layouts. NVDMTLPipeline.m still requires single-sample draws.
- (BOOL)supportsTextureSampleCount:(NSUInteger)sampleCount
{
    return sampleCount == 1 || sampleCount == 2 || sampleCount == 4 || sampleCount == 8;
}

- (BOOL)supportsSampleCount:(NSUInteger)sampleCount
{
    return [self supportsTextureSampleCount:sampleCount];
}

// Argument buffers Tier 2 (NVDMTLArgumentEncoder.m) and counter sampling at
// stage/draw/dispatch/blit boundaries (NVDMTLCounterSampleBuffer.m).
// Hardware-conditional features (raytracing, mesh/object shaders) stay NO.
- (MTLReadWriteTextureTier)readWriteTextureSupport { return MTLReadWriteTextureTierNone; }
- (MTLArgumentBuffersTier)argumentBuffersSupport { return MTLArgumentBuffersTier2; }
- (BOOL)areRasterOrderGroupsSupported { return NO; }
- (BOOL)isDepth24Stencil8PixelFormatSupported { return NO; }
- (BOOL)supportsBCTextureCompression { return NO; }
- (BOOL)isBCTextureCompressionSupported { return self.supportsBCTextureCompression; }
- (BOOL)supportsRaytracing { return NO; }
- (BOOL)supportsRaytracingFromRender { return NO; }
- (BOOL)supportsMeshShaders { return NO; }
- (BOOL)supportsObjectShaders { return NO; }
- (BOOL)supportsVertexAmplificationCount:(NSUInteger)count { return count == 1; }
- (BOOL)supportsDynamicLibraries { return YES; }
- (BOOL)supportsRenderDynamicLibraries { return YES; }
- (BOOL)supportsFunctionPointers { return YES; }
- (BOOL)supportsFunctionPointersFromRender { return YES; }
- (MTLLanguageVersion)maxLanguageVersion { return MTLLanguageVersion3_2; }
- (BOOL)supportsPullModelInterpolation { return NO; }
- (BOOL)supportsBarycentricCoords { return NO; }
- (BOOL)supportsShaderBarycentricCoordinates { return NO; }
- (BOOL)supports32BitFloatFiltering { return YES; }
- (BOOL)supports32BitMSAA { return YES; }
- (BOOL)supportsQueryTextureLOD { return YES; }
- (BOOL)supportsPrimitiveMotionBlur { return NO; }
- (BOOL)supportsCounterSampling:(MTLCounterSamplingPoint)samplingPoint
{
    switch (samplingPoint) {
    case MTLCounterSamplingPointAtStageBoundary:
    case MTLCounterSamplingPointAtDrawBoundary:
    case MTLCounterSamplingPointAtDispatchBoundary:
    case MTLCounterSamplingPointAtBlitBoundary:
        return YES;
    case MTLCounterSamplingPointAtTileDispatchBoundary:
    default:
        return NO;
    }
}

#pragma mark - Command Queues

// rmapi_submit in nvd_rmapi_backend.c already serializes work through fence
// completion. Reuse its TSG, ring and GR context across logical queues, even
// between bursts of short-lived queues (docs/M5G-GR-CHANNEL.md).
- (nullable NVDMTLSubmissionChannel *)acquireSubmissionChannel
{
    @synchronized (self) {
        if (!_submissionChannel)
            _submissionChannel = [[NVDMTLSubmissionChannel alloc] initWithBackend:_backend];
        return _submissionChannel;
    }
}

- (void)retireSubmissionChannel:(NVDMTLSubmissionChannel *)channel
{
    @synchronized (self) {
        if (_submissionChannel == channel)
            _submissionChannel = nil;
    }
}

- (nullable id<MTLCommandQueue>)newCommandQueue
{
    return [[NVDMTLCommandQueue alloc] initWithNVDDevice:self maxCommandBufferCount:64];
}

- (nullable id<MTLCommandQueue>)newCommandQueueWithMaxCommandBufferCount:(NSUInteger)maxCommandBufferCount
{
    return [[NVDMTLCommandQueue alloc] initWithNVDDevice:self
                                   maxCommandBufferCount:maxCommandBufferCount];
}

- (nullable id<MTLCommandQueue>)newCommandQueueWithDescriptor:(MTLCommandQueueDescriptor *)descriptor
{
    NSUInteger count = descriptor ? descriptor.maxCommandBufferCount : 64;
    return [[NVDMTLCommandQueue alloc] initWithNVDDevice:self maxCommandBufferCount:count];
}

#pragma mark - Synchronization

- (id<MTLEvent>)newEvent { return [[NVDMTLEvent alloc] initWithDevice:self]; }
- (id<MTLSharedEvent>)newSharedEvent { return [[NVDMTLSharedEvent alloc] initWithDevice:nil]; }
- (id<MTLSharedEvent>)newSharedEventWithHandle:(MTLSharedEventHandle *)handle
{
    return [NVDMTLSharedEvent fromHandle:handle];
}
- (id<MTLFence>)newFence { return [[NVDMTLFence alloc] initWithDevice:self]; }

#pragma mark - Resources

- (MTLSizeAndAlign)heapBufferSizeAndAlignWithLength:(NSUInteger)length options:(MTLResourceOptions)options
{
    return [NVDMTLHeap bufferLayout:length options:options limit:self.maxBufferLength];
}

- (MTLSizeAndAlign)heapTextureSizeAndAlignWithDescriptor:(MTLTextureDescriptor *)descriptor
{
    return [NVDMTLHeap textureLayout:descriptor limit:self.maxBufferLength];
}

- (nullable id<MTLHeap>)newHeapWithDescriptor:(MTLHeapDescriptor *)descriptor
{
    return [[NVDMTLHeap alloc] initWithDevice:self descriptor:descriptor];
}


- (nullable id<MTLDepthStencilState>)newDepthStencilStateWithDescriptor:(MTLDepthStencilDescriptor *)descriptor
{
    return [[NVDMTLDepthStencilState alloc] initWithDevice:self descriptor:descriptor];
}

- (NSUInteger)minimumLinearTextureAlignmentForPixelFormat:(MTLPixelFormat)format
{
    return nvd_linear_texel_bytes(format) ? self.linearTextureAlignmentBytes : 0;
}

// Metal.framework 25G342 MTLDeviceSPI, Q16@0:8. Match initWithBuffer:
// in NVDMTLResources.m. QuartzCore +0x24d6e4 checks the read-only pitch.
- (NSUInteger)linearTextureAlignmentBytes { return 128; }
- (NSUInteger)deviceLinearTextureAlignmentBytes { return self.linearTextureAlignmentBytes; }
- (NSUInteger)deviceLinearReadOnlyTextureAlignmentBytes { return self.linearTextureAlignmentBytes; }

- (NSUInteger)minimumTextureBufferAlignmentForPixelFormat:(MTLPixelFormat)format
{
    return [self minimumLinearTextureAlignmentForPixelFormat:format];
}

- (nullable id<MTLSamplerState>)newSamplerStateWithDescriptor:(MTLSamplerDescriptor *)descriptor
{
    id<MTLSamplerState> sampler = [[NVDMTLSamplerState alloc] initWithDevice:self descriptor:descriptor];
    if (!sampler && descriptor && descriptor.supportArgumentBuffers) {
        MTLSamplerDescriptor *fallback = [descriptor copy];
        fallback.supportArgumentBuffers = NO;
        sampler = [[NVDMTLSamplerState alloc] initWithDevice:self descriptor:fallback];
    }
    return sampler;
}

- (nullable id<MTLBuffer>)newBufferWithLength:(NSUInteger)length
                                      options:(MTLResourceOptions)options
{
    return [[NVDMTLBuffer alloc] initWithNVDDevice:self
                                            length:length
                                           options:options
                                      initialBytes:NULL];
}

// MTLDeviceSPI @24@0:8^{__IOSurface=}16. SkyLight +0x2e4b6e checks
// for nil. nvd_metal_backend.h permits read-only sample imports only,
// which cannot serve as general-purpose blit destination buffers.
- (nullable id<MTLBuffer>)newBufferWithIOSurface:(IOSurfaceRef)surface
{
    (void)surface;
    return nil;
}

- (nullable id<MTLBuffer>)newBufferWithBytes:(const void *)pointer
                                      length:(NSUInteger)length
                                     options:(MTLResourceOptions)options
{
    return [[NVDMTLBuffer alloc] initWithNVDDevice:self
                                            length:length
                                           options:options
                                      initialBytes:pointer];
}

- (nullable id<MTLBuffer>)newBufferWithBytesNoCopy:(void *)pointer
                                            length:(NSUInteger)length
                                           options:(MTLResourceOptions)options
                                       deallocator:(void (^_Nullable)(void *pointer, NSUInteger length))deallocator
{
    /* Skeleton copies into backend buffer and invokes deallocator on drop if needed. */
    id<MTLBuffer> buf = [[NVDMTLBuffer alloc] initWithNVDDevice:self
                                                         length:length
                                                        options:options
                                                   initialBytes:pointer];
    if (deallocator && pointer) {
        deallocator(pointer, length);
    }
    return buf;
}

- (nullable id<MTLTexture>)newTextureWithDescriptor:(MTLTextureDescriptor *)descriptor
{
    return [[NVDMTLTexture alloc] initWithNVDDevice:self descriptor:descriptor];
}

- (nullable id<MTLTexture>)newTextureWithDescriptor:(MTLTextureDescriptor *)descriptor
                                         iosurface:(IOSurfaceRef)surface
                                             plane:(NSUInteger)plane
{
    return [[NVDMTLTexture alloc] initWithNVDDevice:self descriptor:descriptor iosurface:surface plane:plane];
}

// Metal.framework 25G342 _MTLDevice, measured with method_getTypeEncoding:
// @48@0:8@16^{__IOSurface=}24Q32Q40. Only single-slice textures are supported.
- (nullable id<MTLTexture>)newTextureWithDescriptor:(MTLTextureDescriptor *)descriptor
                                         iosurface:(IOSurfaceRef)surface
                                             plane:(NSUInteger)plane
                                             slice:(NSUInteger)slice
{
    return slice == 0 ? [self newTextureWithDescriptor:descriptor iosurface:surface plane:plane] : nil;
}

// MTLDeviceSPI on 25G342, @48@0:8^v16Q24@32@?40. RenderBox +0xa198f
// passes a v24@?0^v8Q16 block and checks for nil. We cannot alias arbitrary
// client storage as a texture. On failure ownership stays with the caller.
- (nullable id<MTLTexture>)newTextureWithBytesNoCopy:(void *)bytes length:(NSUInteger)length
    descriptor:(MTLTextureDescriptor *)descriptor deallocator:(void (^_Nullable)(void *, NSUInteger))deallocator
{
    (void)bytes; (void)length; (void)descriptor; (void)deallocator;
    return nil;
}

// QuartzCore MetalContext::copy_image_to_texture asks for a tiled
// no-copy import. MTLIOAccelDevice (Metal.framework) measured with
// method_getTypeEncoding: @56@0:8^v16Q24@32Q40Q48. We cannot import an
// arbitrary external tiled allocation. Decline without touching its bytes.
- (nullable id<MTLTexture>)newTiledTextureWithBytesNoCopy:(void *)bytes length:(NSUInteger)length
    descriptor:(MTLTextureDescriptor *)descriptor offset:(NSUInteger)offset bytesPerRow:(NSUInteger)pitch
{
    (void)bytes; (void)length; (void)descriptor; (void)offset; (void)pitch;
    return nil;
}

#pragma mark - Metal 3 / Metal 3.2 Factories

- (nullable id)newIndirectArgumentBufferLayoutWithStructType:(MTLStructType *)structType
{
    return [[NVDMTLIndirectArgumentBufferLayout alloc] initWithStructType:structType device:self];
}

- (nullable id<MTLArgumentEncoder>)newArgumentEncoderWithLayout:(id)layout
{
    if (![layout isKindOfClass:[NVDMTLIndirectArgumentBufferLayout class]])
        return nil;
    return [[NVDMTLArgumentEncoder alloc] initWithDevice:self
                                              structType:((NVDMTLIndirectArgumentBufferLayout *)layout).structType];
}

- (nullable id<MTLArgumentEncoder>)newIndirectArgumentEncoderWithLayout:(id)layout
{
    return [self newArgumentEncoderWithLayout:layout];
}

- (nullable id<MTLArgumentEncoder>)newArgumentEncoderWithArguments:(NSArray<MTLArgumentDescriptor *> *)arguments
{
    return [[NVDMTLArgumentEncoder alloc] initWithDevice:self arguments:arguments];
}

- (id<MTLArgumentEncoder>)newArgumentEncoderWithBufferBinding:(id<MTLBufferBinding>)bufferBinding
{
    return [[NVDMTLArgumentEncoder alloc] initWithDevice:self bufferBinding:bufferBinding];
}

- (nullable id<MTLIndirectCommandBuffer>)newIndirectCommandBufferWithDescriptor:(MTLIndirectCommandBufferDescriptor *)descriptor
                                                                maxCommandCount:(NSUInteger)maxCount
                                                                        options:(MTLResourceOptions)options
{
    return [[NVDMTLIndirectCommandBuffer alloc] initWithDevice:self
                                                    descriptor:descriptor
                                               maxCommandCount:maxCount
                                                       options:options];
}

- (nullable id<MTLIOCommandQueue>)newIOCommandQueueWithDescriptor:(MTLIOCommandQueueDescriptor *)descriptor
                                                            error:(NSError *__autoreleasing _Nullable *)error
{
    return [[NVDMTLIOCommandQueue alloc] initWithDevice:self descriptor:descriptor error:error];
}

- (nullable id<MTLIOFileHandle>)newIOFileHandleWithURL:(NSURL *)url
                                                 error:(NSError *__autoreleasing _Nullable *)error
{
    return [[NVDMTLIOFileHandle alloc] initWithURL:url error:error];
}

- (nullable id<MTLIOFileHandle>)newIOFileHandleWithURL:(NSURL *)url
                                     compressionMethod:(MTLIOCompressionMethod)compressionMethod
                                                 error:(NSError *__autoreleasing _Nullable *)error
{
    return [[NVDMTLIOFileHandle alloc] initWithURL:url compressionMethod:compressionMethod error:error];
}

- (nullable id<MTLIOFileHandle>)newIOHandleWithURL:(NSURL *)url
                                             error:(NSError *__autoreleasing _Nullable *)error
{
    return [self newIOFileHandleWithURL:url error:error];
}

- (nullable id<MTLIOFileHandle>)newIOHandleWithURL:(NSURL *)url
                                 compressionMethod:(MTLIOCompressionMethod)compressionMethod
                                             error:(NSError *__autoreleasing _Nullable *)error
{
    return [self newIOFileHandleWithURL:url compressionMethod:compressionMethod error:error];
}

- (nullable NSArray<id<MTLCounterSet>> *)counterSets
{
    return @[ [NVDMTLCounterSet timestampCounterSet] ];
}

- (nullable id<MTLCounterSampleBuffer>)newCounterSampleBufferWithDescriptor:(MTLCounterSampleBufferDescriptor *)descriptor
                                                                      error:(NSError *__autoreleasing _Nullable *)error
{
    return [[NVDMTLCounterSampleBuffer alloc] initWithDevice:self descriptor:descriptor error:error];
}

- (void)sampleTimestamps:(MTLTimestamp *)cpuTimestamp gpuTimestamp:(MTLTimestamp *)gpuTimestamp
{
    uint64_t ts = nvdMonotonicTimestampNS();
    if (cpuTimestamp) *cpuTimestamp = ts;
    if (gpuTimestamp) *gpuTimestamp = ts;
}

- (nullable id<MTLResidencySet>)newResidencySetWithDescriptor:(MTLResidencySetDescriptor *)desc
                                                        error:(NSError *__autoreleasing _Nullable *)error
{
    return [[NVDMTLResidencySet alloc] initWithDevice:self descriptor:desc error:error];
}

#pragma mark - Binary archives

// On 25G342 _MTLDevice +0x116368 (Metal image offset) directly creates
// _MTLBinaryArchive. Its loader asserts when targetDeviceArchitecture is nil.
// Keep both entry points local, including the options form in NVDriver's
// src/userspace/nvmtl/src/NVMTLDevice.mm.
- (nullable id<MTLBinaryArchive>)newBinaryArchiveWithDescriptor:(MTLBinaryArchiveDescriptor *)descriptor
                                                         error:(NSError *__autoreleasing _Nullable *)error
{
    return [self newBinaryArchiveWithDescriptor:descriptor options:0 error:error];
}

- (nullable id<MTLBinaryArchive>)newBinaryArchiveWithDescriptor:(MTLBinaryArchiveDescriptor *)descriptor
                                                       options:(NSUInteger)options
                                                         error:(NSError *__autoreleasing _Nullable *)error
{
    return [[NVDMTLBinaryArchive alloc] initWithDevice:self descriptor:descriptor options:options error:error];
}

#pragma mark - Libraries & Compute Pipelines

- (nullable id<MTLLibrary>)newLibraryWithSource:(NSString *)source
                                        options:(nullable MTLCompileOptions *)options
                                          error:(NSError *__autoreleasing _Nullable *)error
{
    MTLCompileOptions *opts = options ? [options copy] : nil;
    if (opts && opts.languageVersion > MTLLanguageVersion3_2) {
        if (error)
            *error = nvdMakeError(3, @"Unsupported Metal Shading Language version");
        return nil;
    }
    return [super newLibraryWithSource:source options:opts error:error];
}

- (void)newLibraryWithSource:(NSString *)source
                     options:(nullable MTLCompileOptions *)options
           completionHandler:(MTLNewLibraryCompletionHandler)completionHandler
{
    NSError *err = nil;
    id<MTLLibrary> lib = [self newLibraryWithSource:source options:options error:&err];
    if (completionHandler)
        completionHandler(lib, err);
}

- (nullable id<MTLLibrary>)newLibraryWithStitchedDescriptor:(MTLStitchedLibraryDescriptor *)descriptor
                                                      error:(NSError *__autoreleasing _Nullable *)error
{
    if (!descriptor) {
        if (error)
            *error = [NSError errorWithDomain:MTLLibraryErrorDomain
                                         code:MTLLibraryErrorCompileFailure
                                     userInfo:@{ NSLocalizedDescriptionKey : @"MTLStitchedLibraryDescriptor is nil" }];
        return nil;
    }
    if ((descriptor.options & MTLStitchedLibraryOptionFailOnBinaryArchiveMiss) != 0) {
        BOOL found = NO;
        for (id<MTLBinaryArchive> arch in descriptor.binaryArchives) {
            if ([arch isKindOfClass:[NVDMTLBinaryArchive class]] &&
                [(NVDMTLBinaryArchive *)arch hasStitchedLibraryForDescriptor:descriptor]) {
                found = YES;
                break;
            }
        }
        if (!found) {
            if (error)
                *error = [NSError errorWithDomain:MTLLibraryErrorDomain
                                             code:MTLLibraryErrorCompileFailure
                                         userInfo:@{ NSLocalizedDescriptionKey : @"Stitched library not found in binaryArchives" }];
            return nil;
        }
    }

    BOOL allFrameworkFunctions = descriptor.functions.count > 0;
    for (id<MTLFunction> fn in descriptor.functions) {
        if ([fn isKindOfClass:[NVDMTLFunction class]]) {
            allFrameworkFunctions = NO;
            break;
        }
    }
    if (allFrameworkFunctions) {
        MTLStitchedLibraryDescriptor *cleanDesc = [descriptor copy];
        cleanDesc.binaryArchives = @[];
        cleanDesc.options = MTLStitchedLibraryOptionNone;
        NSError *superErr = nil;
        id<MTLLibrary> superLib = [super newLibraryWithStitchedDescriptor:cleanDesc error:&superErr];
        if (superLib)
            return superLib;
    }
    return nvdBuildStitchedLibrary(self, descriptor, error);
}

- (void)newLibraryWithStitchedDescriptor:(MTLStitchedLibraryDescriptor *)descriptor
                       completionHandler:(MTLNewLibraryCompletionHandler)completionHandler
{
    NSError *err = nil;
    id<MTLLibrary> lib = [self newLibraryWithStitchedDescriptor:descriptor error:&err];
    if (completionHandler)
        completionHandler(lib, err);
}

- (nullable id<MTLDynamicLibrary>)newDynamicLibrary:(id<MTLLibrary>)library
                                              error:(NSError *__autoreleasing _Nullable *)error
{
    return [[NVDMTLDynamicLibrary alloc] initWithDevice:self library:library error:error];
}

- (nullable id<MTLDynamicLibrary>)newDynamicLibrary:(id<MTLLibrary>)library
                                  computeDescriptor:(nullable MTLComputePipelineDescriptor *)descriptor
                                              error:(NSError *__autoreleasing _Nullable *)error
{
    (void)descriptor;
    return [self newDynamicLibrary:library error:error];
}

- (nullable id<MTLDynamicLibrary>)newDynamicLibraryWithURL:(NSURL *)url
                                                   options:(NSUInteger)options
                                                     error:(NSError *__autoreleasing _Nullable *)error
{
    (void)options;
    return [[NVDMTLDynamicLibrary alloc] initWithDevice:self url:url error:error];
}

- (nullable id<MTLDynamicLibrary>)newDynamicLibraryWithURL:(NSURL *)url
                                                     error:(NSError *__autoreleasing _Nullable *)error
{
    return [self newDynamicLibraryWithURL:url options:0 error:error];
}

- (nullable id<MTLDynamicLibrary>)newDynamicLibraryFromURL:(NSURL *)url
                                                     error:(NSError *__autoreleasing _Nullable *)error
{
    return [self newDynamicLibraryWithURL:url options:0 error:error];
}

- (nullable id<MTLRenderPipelineState>)newRenderPipelineStateWithDescriptor:(MTLRenderPipelineDescriptor *)descriptor
                                                                      error:(NSError *__autoreleasing _Nullable *)error
{
    return [[NVDMTLRenderPipelineState alloc] initWithDevice:self
                                                  descriptor:descriptor
                                                     options:MTLPipelineOptionNone
                                                  reflection:nil
                                                       error:error];
}

- (nullable id<MTLRenderPipelineState>)newRenderPipelineStateWithDescriptor:(MTLRenderPipelineDescriptor *)descriptor
    options:(MTLPipelineOption)options reflection:(MTLAutoreleasedRenderPipelineReflection *_Nullable)reflection
    error:(NSError *__autoreleasing _Nullable *)error
{
    return [[NVDMTLRenderPipelineState alloc] initWithDevice:self
                                                  descriptor:descriptor
                                                     options:options
                                                  reflection:reflection
                                                       error:error];
}

- (void)newRenderPipelineStateWithDescriptor:(MTLRenderPipelineDescriptor *)descriptor
                           completionHandler:(MTLNewRenderPipelineStateCompletionHandler)completionHandler
{
    NSError *err = nil;
    id<MTLRenderPipelineState> pso = [self newRenderPipelineStateWithDescriptor:descriptor error:&err];
    if (completionHandler)
        completionHandler(pso, err);
}

- (void)newRenderPipelineStateWithDescriptor:(MTLRenderPipelineDescriptor *)descriptor
                                     options:(MTLPipelineOption)options
                           completionHandler:(MTLNewRenderPipelineStateWithReflectionCompletionHandler)completionHandler
{
    NSError *err = nil;
    MTLRenderPipelineReflection *refl = nil;
    id<MTLRenderPipelineState> pso = [self newRenderPipelineStateWithDescriptor:descriptor
                                                                        options:options
                                                                     reflection:&refl
                                                                          error:&err];
    if (completionHandler)
        completionHandler(pso, refl, err);
}

- (NVDMTLLibrary *)newOfflineLibraryWithFunctions:(NSDictionary<NSString *, NSData *> *)functions
                                           irKind:(nvd_shader_ir_kind_t)irKind
{
    return [[NVDMTLLibrary alloc] initWithNVDDevice:self
                                          functions:functions
                                             irKind:irKind];
}

- (nullable id<MTLComputePipelineState>)newComputePipelineStateWithFunction:(id<MTLFunction>)computeFunction
                                                                      error:(NSError *__autoreleasing _Nullable *)error
{
    MTLComputePipelineDescriptor *desc = [[MTLComputePipelineDescriptor alloc] init];
    desc.computeFunction = computeFunction;
    return [self newComputePipelineStateWithDescriptor:desc
                                               options:MTLPipelineOptionNone
                                            reflection:nil
                                                 error:error];
}

- (nullable id<MTLComputePipelineState>)newComputePipelineStateWithFunction:(id<MTLFunction>)computeFunction
                                                                    options:(MTLPipelineOption)options
                                                                 reflection:(MTLAutoreleasedComputePipelineReflection *_Nullable)reflection
                                                                      error:(NSError *__autoreleasing _Nullable *)error
{
    MTLComputePipelineDescriptor *desc = [[MTLComputePipelineDescriptor alloc] init];
    desc.computeFunction = computeFunction;
    return [self newComputePipelineStateWithDescriptor:desc
                                               options:options
                                            reflection:reflection
                                                 error:error];
}

- (nullable id<MTLComputePipelineState>)newComputePipelineStateWithDescriptor:(MTLComputePipelineDescriptor *)descriptor
                                                                      options:(MTLPipelineOption)options
                                                                   reflection:(MTLAutoreleasedComputePipelineReflection *_Nullable)reflection
                                                                        error:(NSError *__autoreleasing _Nullable *)error
{
    return nvdCompileComputePipeline(self, descriptor, options, reflection, error);
}

- (void)newComputePipelineStateWithFunction:(id<MTLFunction>)computeFunction
                          completionHandler:(MTLNewComputePipelineStateCompletionHandler)completionHandler
{
    NSError *err = nil;
    id<MTLComputePipelineState> pso = [self newComputePipelineStateWithFunction:computeFunction error:&err];
    if (completionHandler)
        completionHandler(pso, err);
}

- (void)newComputePipelineStateWithFunction:(id<MTLFunction>)computeFunction
                                    options:(MTLPipelineOption)options
                          completionHandler:(MTLNewComputePipelineStateWithReflectionCompletionHandler)completionHandler
{
    NSError *err = nil;
    MTLComputePipelineReflection *refl = nil;
    id<MTLComputePipelineState> pso = [self newComputePipelineStateWithFunction:computeFunction
                                                                        options:options
                                                                     reflection:&refl
                                                                          error:&err];
    if (completionHandler)
        completionHandler(pso, refl, err);
}

- (void)newComputePipelineStateWithDescriptor:(MTLComputePipelineDescriptor *)descriptor
                                      options:(MTLPipelineOption)options
                            completionHandler:(MTLNewComputePipelineStateWithReflectionCompletionHandler)completionHandler
{
    NSError *err = nil;
    MTLComputePipelineReflection *refl = nil;
    id<MTLComputePipelineState> pso = [self newComputePipelineStateWithDescriptor:descriptor
                                                                          options:options
                                                                       reflection:&refl
                                                                            error:&err];
    if (completionHandler)
        completionHandler(pso, refl, err);
}

@end
