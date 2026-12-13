/* SPDX-License-Identifier: MIT
 *
 * Standalone host test for NVDMetal.bundle.
 *
 * dlopen()s NVDMetal.bundle, verifies Metal.framework's _MTLDevice subclass
 * invariant, instantiates NVDMTLDevice in offline mock mode (no IOKit open),
 * runs buffer/texture/blit/compute/commit tests, verifies Mesa nil Turing
 * texture layouts, verifies in-process MSL -> AIR -> NIR -> NAK -> SM 75 SASS
 * compilation on real Metal shaders (vec_add, saxpy), and verifies clean error
 * handling for malformed AIR bitcode.
 */

#import <Foundation/Foundation.h>
#import <IOKit/IOKitLib.h>
#import <Metal/Metal.h>
#import <MetalPerformanceShaders/MetalPerformanceShaders.h>

#include <dlfcn.h>
#include <objc/runtime.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#import "NVDMTLPrivate.h"
#include "nvd_mock_backend.h"
#include "nvd_pcie_rate.h"
#include "nvd_pushbuf.h"
#include "nvd_rmapi_backend.h"
#include "nvd_turing_qmd.h"

#define CHECK(cond, fmt, ...)                                                   \
    do {                                                                        \
        if (!(cond)) {                                                          \
            fprintf(stderr, "FAIL [%s:%d]: " fmt "\n", __FILE__, __LINE__,      \
                    ##__VA_ARGS__);                                             \
            return EXIT_FAILURE;                                                \
        }                                                                       \
    } while (0)

typedef void (*fn_get_stats_t)(const nvd_backend_t *, nvd_mock_stats_t *);
typedef size_t (*fn_get_records_t)(const nvd_backend_t *, nvd_mock_cmd_record_t *, size_t);
typedef size_t (*fn_get_shader_records_t)(const nvd_backend_t *, nvd_mock_shader_record_t *, size_t);

typedef void (*fn_rmapi_get_stats_t)(const nvd_backend_t *, nvd_rmapi_stats_t *);
typedef size_t (*fn_rmapi_get_submissions_t)(const nvd_backend_t *, nvd_rmapi_submission_record_t *, size_t);
typedef const void *(*fn_rmapi_gpu_va_to_cpu_t)(const nvd_backend_t *, uint64_t, size_t);
typedef uint64_t (*fn_rmapi_shader_gpu_va_t)(const nvd_backend_t *, const nvd_shader_t *);
typedef nvd_pb_hdr_decoded_t (*fn_pb_hdr_decode_t)(uint32_t);
typedef void (*fn_gpfifo_decode_t)(uint64_t, uint64_t *, uint32_t *, bool *);
typedef void (*fn_qmd_decode_t)(const nvd_turing_qmd_t *, nvd_turing_qmd_decoded_t *);
typedef bool (*fn_rmapi_fail_control_t)(nvd_backend_t *, uint32_t, uint32_t);
typedef bool (*fn_rmapi_stall_t)(nvd_backend_t *);

@protocol NVDRenderBoxCommand <MTLCommandBuffer>
- (BOOL)commitAndWaitUntilSubmitted;
- (id<MTLCommandEncoder>)debugCommandEncoder;
@end

@protocol NVDTestDeviceIntrospect <NSObject>
- (NSUInteger)linearTextureAlignmentBytes;
- (NSUInteger)deviceLinearTextureAlignmentBytes;
- (NSUInteger)deviceLinearReadOnlyTextureAlignmentBytes;
- (id<MTLBuffer>)newBufferWithIOSurface:(IOSurfaceRef)surface;
- (id<MTLTexture>)newTextureWithBytesNoCopy:(void *)bytes length:(NSUInteger)length
    descriptor:(MTLTextureDescriptor *)descriptor deallocator:(void (^)(void *, NSUInteger))deallocator;
- (id<MTLTexture>)newTiledTextureWithBytesNoCopy:(void *)bytes length:(NSUInteger)length
    descriptor:(MTLTextureDescriptor *)descriptor offset:(NSUInteger)offset bytesPerRow:(NSUInteger)pitch;
+ (nullable instancetype)newOfflineRmapiDevice;
- (nullable instancetype)initWithAcceleratorPort:(io_service_t)port;
- (id)_deviceWrapper;
- (void)_setDeviceWrapper:(nullable id)wrapper;
- (nvd_backend_t *)backend;
- (BOOL)supportPriorityBand;
- (NSUInteger)maxTextureWidth2D;
- (NSUInteger)maxTextureHeight2D;
- (id<MTLLibrary>)newOfflineLibraryWithFunctions:(NSDictionary<NSString *, NSData *> *)functions
                                          irKind:(nvd_shader_ir_kind_t)irKind;
@end

@protocol NVDTestPipelineIntrospect <NSObject>
- (nvd_shader_t *)backendShader;
- (nullable NSData *)sassData;
- (NSUInteger)sassSize;
- (uint32_t)gprCount;
- (uint32_t)instructionCount;
- (uint32_t)barrierCount;
- (uint32_t)bufferBindingMask;
- (uint32_t)smVersion;
@end

@protocol NVDTestTextureIntrospect <NSObject>
- (BOOL)nilLayoutValid;
- (uint64_t)nilSizeBytes;
- (uint32_t)nilAlignBytes;
- (uint16_t)nilTileMode;
- (uint32_t)nilGobHeight;
- (uint8_t)nilGobType;
@end

@protocol NVDCompositorQueueSPI <MTLCommandQueue>
- (void)setCompletionQueue:(nullable dispatch_queue_t)queue;
@end

@protocol NVDResourceAnnotationSPI <MTLResource>
@property (atomic) pid_t responsibleProcess;
- (BOOL)isPurgeable;
- (BOOL)isComplete;
- (BOOL)isWriteComplete;
- (void)waitUntilComplete;
- (NSUInteger)resourceSize;
- (MTLResourceOptions)unfilteredResourceOptions;
- (BOOL)doesAliasResource:(id<MTLResource>)resource;
- (BOOL)doesAliasAllResources:(const id<MTLResource> *)resources count:(NSUInteger)count;
- (BOOL)doesAliasAnyResources:(const id<MTLResource> *)resources count:(NSUInteger)count;
@end

@protocol NVDCompositorBuffer <MTLBuffer, NVDResourceAnnotationSPI>
- (IOSurfaceRef)iosurface;
- (id<MTLTexture>)newLinearTextureWithDescriptor:(MTLTextureDescriptor *)d
    offset:(NSUInteger)offset bytesPerRow:(NSUInteger)pitch bytesPerImage:(NSUInteger)image;
- (id<MTLTexture>)newTiledTextureWithDescriptor:(MTLTextureDescriptor *)d
    offset:(NSUInteger)offset bytesPerRow:(NSUInteger)pitch;
@end

@protocol NVDCompositorTexture <MTLTexture, NVDResourceAnnotationSPI>
- (BOOL)isCompressed;
- (NSUInteger)compressionFootprint;
- (NSUInteger)sparseSurfaceDefaultValue;
- (NSUInteger)rotation;
- (void)didModifyData;
@end

// VFX 203.100.3 uses the result of MTLCopyDeviceForRegistryID as a weak
// key. Exercise the final device lookup without registering a live service.
static int test_device_wrapper(id<NVDTestDeviceIntrospect> device)
{
    Class systemDevice = NSClassFromString(@"MTLIOAccelDevice");
    SEL selectors[] = { @selector(_deviceWrapper), @selector(_setDeviceWrapper:) };
    for (unsigned i = 0; i < 2; ++i) {
        Method actual = class_getInstanceMethod([device class], selectors[i]);
        Method expected = class_getInstanceMethod(systemDevice, selectors[i]);
        CHECK(actual && expected &&
              !strcmp(method_getTypeEncoding(actual), method_getTypeEncoding(expected)),
              "device wrapper ABI mismatch for %s", sel_getName(selectors[i]));
    }

    NSMapTable *cache = [NSMapTable weakToStrongObjectsMapTable];
    __weak id manager;
    @autoreleasepool {
        id value = [NSObject new];
        manager = value;
        [cache setObject:value forKey:[device _deviceWrapper]];
    }
    CHECK(manager && [cache objectForKey:device] == manager,
          "VFX resource manager lost after releasing the creator's reference");

    __weak id retiredWrapper;
    @autoreleasepool {
        Class<NVDTestDeviceIntrospect> cls = (Class<NVDTestDeviceIntrospect>)[device class];
        id<NVDTestDeviceIntrospect> inner = [cls newOfflineRmapiDevice];
        id<NVDTestDeviceIntrospect> outer = [cls newOfflineRmapiDevice];
        CHECK(inner && outer, "mock wrappers unavailable");
        retiredWrapper = inner;
        [device _setDeviceWrapper:inner];
        [inner _setDeviceWrapper:outer];
        CHECK([device _deviceWrapper] == outer, "outermost device wrapper not returned");
        [inner _setDeviceWrapper:nil];
        CHECK([device _deviceWrapper] == inner, "cleared wrapper still in use");
    }
    CHECK(!retiredWrapper && [device _deviceWrapper] == device,
          "device retained its wrapper or failed to fall back to itself");
    printf("  PASS: VFX device cache lifetime and weak Metal wrapper chain\n");
    return EXIT_SUCCESS;
}

// MPSCore initialization previously raised newHeapWithDescriptor: in Geekbench 7.
// Use the public SDK entry points on the mock device, without GPU submission.
static int test_mps_init(Class deviceClass)
{
    id<MTLDevice> device = [(id)deviceClass newOfflineRmapiDevice];
    CHECK(device, "MPS mock device creation failed");
    @try {
        CHECK(MPSSupportsMTLDevice(device), "MPS rejected mock device");
        MPSMatrixMultiplication *matmul = [[MPSMatrixMultiplication alloc]
            initWithDevice:device resultRows:4 resultColumns:4 interiorColumns:4];
        MPSImageGaussianBlur *blur = [[MPSImageGaussianBlur alloc] initWithDevice:device sigma:1];
        CHECK(matmul && blur, "MPS kernel initialization failed");
    } @catch (NSException *exception) {
        fprintf(stderr, "FAIL: MPS initialization: %s\n", exception.description.UTF8String);
        return EXIT_FAILURE;
    }
    printf("  PASS: MPS device, matrix multiplication and Gaussian blur initialization (mock)\n");
    return EXIT_SUCCESS;
}

static int test_heaps(id<MTLDevice> device)
{
    CHECK(device, "heap mock device creation failed");
    const MTLResourceOptions shared = MTLResourceStorageModeShared;
    const MTLResourceOptions gpuOnly = MTLResourceStorageModePrivate;
    MTLSizeAndAlign bufferSize = [device heapBufferSizeAndAlignWithLength:257 options:shared];
    CHECK(bufferSize.align == 256 && bufferSize.size >= 257 && bufferSize.size <= 512,
          "unexpected heap buffer requirements");

    MTLHeapDescriptor *desc = [MTLHeapDescriptor new];
    desc.storageMode = MTLStorageModeShared;
    desc.type = MTLHeapTypeAutomatic;
    desc.size = 0;
    CHECK(![device newHeapWithDescriptor:desc], "empty heap accepted");
    desc.size = NSUIntegerMax;
    CHECK(![device newHeapWithDescriptor:desc] &&
          ![device heapBufferSizeAndAlignWithLength:NSUIntegerMax options:shared].size &&
          ![device heapBufferSizeAndAlignWithLength:0 options:shared].size &&
          ![device heapBufferSizeAndAlignWithLength:1 options:MTLResourceStorageModeManaged].size &&
          ![device heapBufferSizeAndAlignWithLength:1 options:MTLResourceHazardTrackingModeTracked].size &&
          ![device heapBufferSizeAndAlignWithLength:1 options:(1UL << 31)].size,
          "heap accepted unsupported size or resource options");
    desc.size = 4095;
    id<MTLHeap> heap = [device newHeapWithDescriptor:desc];
    CHECK(heap && heap.device == device && heap.size == 4096 && heap.usedSize == 0,
          "automatic heap metadata mismatch");
    CHECK(heap.currentAllocatedSize == heap.size && heap.allocatedSize == heap.size &&
          heap.hazardTrackingMode == MTLHazardTrackingModeUntracked &&
          ![heap newBufferWithLength:256 options:shared offset:0] &&
          ![heap maxAvailableSizeWithAlignment:3], "invalid automatic heap mode or alignment");
    @autoreleasepool {
        id<MTLBuffer> blocks[4] = { nil };
        @autoreleasepool {
            for (NSUInteger i = 0; i < 4; ++i) {
                blocks[i] = [heap newBufferWithLength:1024 options:shared];
                CHECK(blocks[i] && blocks[i].heap == heap && blocks[i].heapOffset == 0 && blocks[i].gpuAddress == blocks[0].gpuAddress + i * 1024,
                      "automatic heap allocation %lu failed", (unsigned long)i);
            }
            CHECK(heap.usedSize == 4096 && ![heap newBufferWithLength:256 options:shared],
                  "full heap accepted another buffer");
            blocks[1] = blocks[3] = nil;
        }
        CHECK(heap.usedSize == 2048 && [heap maxAvailableSizeWithAlignment:256] == 1024 &&
              ![heap newBufferWithLength:2048 options:shared], "fragmented heap overallocated");
        CHECK(![blocks[2] isAliasable], "new automatic buffer already aliasable");
        [blocks[2] makeAliasable];
        CHECK([blocks[2] isAliasable] && heap.usedSize == 1024 &&
              [heap maxAvailableSizeWithAlignment:2048] == 2048, "aliasing did not merge free ranges");
        id<MTLBuffer> reused = [heap newBufferWithLength:3072 options:shared];
        CHECK(reused && reused.gpuAddress == blocks[0].gpuAddress + 1024 && heap.usedSize == 4096,
              "automatic heap failed to reuse released range");
        CHECK([(id<NVDResourceAnnotationSPI>)reused doesAliasResource:blocks[2]] &&
              ![(id<NVDResourceAnnotationSPI>)reused doesAliasResource:blocks[0]],
              "automatic heap alias check ignored the internal offset");
    }
    CHECK(heap.usedSize == 0, "automatic heap leaked a range");

    desc.type = MTLHeapTypePlacement;
    __weak id<MTLHeap> weakHeap;
    @autoreleasepool {
        id<MTLBuffer> survivor;
        @autoreleasepool {
            id<MTLHeap> placement = [device newHeapWithDescriptor:desc];
            CHECK(placement && placement.type == MTLHeapTypePlacement, "placement heap creation failed");
            weakHeap = placement;
            CHECK(![placement newBufferWithLength:256 options:shared offset:1] &&
                  ![placement newBufferWithLength:512 options:shared offset:3840] &&
                  ![placement newBufferWithLength:512 options:shared offset:NSUIntegerMax - 255] &&
                  ![placement newBufferWithLength:256 options:gpuOnly offset:0],
                  "placement heap accepted an invalid range or storage mode");
            id<MTLBuffer> base = [placement newBufferWithLength:1024 options:shared offset:0];
            survivor = [placement newBufferWithLength:1024 options:shared offset:512];
            CHECK(base.contents && survivor.contents && survivor.heap == placement && survivor.heapOffset == 512 &&
                  base.gpuAddress && survivor.gpuAddress == base.gpuAddress + 512 && placement.usedSize == 1536,
                  "overlapping placement buffers have wrong addresses or accounting");
            ((uint8_t *)base.contents)[512] = 0x5a;
            CHECK(((uint8_t *)survivor.contents)[0] == 0x5a, "placement buffers do not alias");

            MTLTextureDescriptor *td = [MTLTextureDescriptor
                texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm width:33 height:2 mipmapped:NO];
            td.storageMode = MTLStorageModeShared;
            td.usage = MTLTextureUsageShaderRead;
            MTLSizeAndAlign textureSize = [device heapTextureSizeAndAlignWithDescriptor:td];
            CHECK(textureSize.align == 256 && textureSize.size == 512, "linear heap texture pitch mismatch");
            id<MTLTexture> texture = [placement newTextureWithDescriptor:td offset:768];
            CHECK(texture && texture.heap == placement && texture.heapOffset == 768 && placement.usedSize == 1536,
                  "nested placement texture range mismatch");
            CHECK([texture setPurgeableState:MTLPurgeableStateVolatile] == MTLPurgeableStateNonVolatile &&
                  [placement setPurgeableState:MTLPurgeableStateKeepCurrent] == MTLPurgeableStateVolatile &&
                  [base setPurgeableState:MTLPurgeableStateNonVolatile] == MTLPurgeableStateVolatile &&
                  ![(id<NVDResourceAnnotationSPI>)texture isPurgeable] &&
                  [(id<NVDResourceAnnotationSPI>)texture doesAliasResource:survivor],
                  "placement buffer and texture did not share heap state");
            uint32_t pixel = 0xa1b2c3d4;
            [texture replaceRegion:MTLRegionMake2D(32, 1, 1, 1) mipmapLevel:0 withBytes:&pixel bytesPerRow:4];
            CHECK(!memcmp((uint8_t *)survivor.contents + (768 - 512) + 256 + 32 * 4, &pixel, sizeof(pixel)),
                  "heap texture write ignored offset or padded row pitch");
            (void)base.length; /* Keep both overlapping ranges alive through the texture check. */
        }
        CHECK(weakHeap && survivor.heap == weakHeap && weakHeap.usedSize == 1024 &&
              ((uint8_t *)survivor.contents)[0] == 0x5a, "buffer did not retain its placement heap");
    }
    CHECK(!weakHeap, "placement heap retained after last resource release");

    desc.type = MTLHeapTypeAutomatic;
    desc.storageMode = MTLStorageModePrivate;
    id<MTLHeap> privateHeap = [device newHeapWithDescriptor:desc];
    @autoreleasepool {
        MTLTextureDescriptor *td = [MTLTextureDescriptor
            texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm width:1 height:1 mipmapped:NO];
        td.storageMode = MTLStorageModePrivate;
        td.usage = MTLTextureUsageRenderTarget;
        id<MTLTexture> t = [privateHeap newTextureWithDescriptor:td];
        CHECK(t && !t.buffer && t.heap == privateHeap && t.allocatedSize == 256 &&
              privateHeap.usedSize == 256, "private heap texture metadata mismatch");
        [t makeAliasable];
        [t makeAliasable];
        CHECK([t isAliasable] && !privateHeap.usedSize, "private texture release failed");
        td.usage = MTLTextureUsageShaderWrite | 0x10000;
        td.pixelFormat = MTLPixelFormatBGRA8Unorm_sRGB;
        id<MTLTexture> writable = [privateHeap newTextureWithDescriptor:td];
        CHECK(writable && writable.usage == td.usage, "writable heap texture rejected or usage lost");
    }
    id<MTLBuffer> first = [privateHeap newBufferWithLength:256 options:gpuOnly];
    id<MTLBuffer> second = [privateHeap newBufferWithLength:256 options:gpuOnly];
    id<MTLBuffer> readback = [device newBufferWithLength:512 options:shared];
    CHECK(first && second && !first.contents && !second.contents && second.heapOffset == 0 && second.gpuAddress == first.gpuAddress + 256 && readback.contents,
          "private heap buffer creation or CPU access mismatch");
    id<MTLCommandQueue> queue = [device newCommandQueue];
    id<MTLCommandBuffer> cmd = [queue commandBuffer];
    id<MTLBlitCommandEncoder> blit = [cmd blitCommandEncoder];
    CHECK(blit, "private heap blit encoder unavailable");
    [blit fillBuffer:first range:NSMakeRange(0, 256) value:0x33];
    [blit fillBuffer:second range:NSMakeRange(0, 256) value:0xee];
    [blit copyFromBuffer:first sourceOffset:0 toBuffer:readback destinationOffset:0 size:256];
    [blit copyFromBuffer:second sourceOffset:0 toBuffer:readback destinationOffset:256 size:256];
    [blit endEncoding];
    [cmd commit];
    [cmd waitUntilCompleted];
    CHECK(cmd.status == MTLCommandBufferStatusCompleted, "private heap blit failed");
    for (NSUInteger i = 0; i < 512; ++i)
        CHECK(((uint8_t *)readback.contents)[i] == (i < 256 ? 0x33 : 0xee),
              "private heap readback mismatch at byte %lu", (unsigned long)i);
    printf("  PASS: automatic and placement heaps, texture aliasing, private blit readback\n");
    return EXIT_SUCCESS;
}

// MTLSharedEventListener initialization may return nil with iokit-open
// denied. Only its public dispatchQueue getter is needed by the driver.
@interface NVDOfflineListener : NSObject
@property (strong) dispatch_queue_t dispatchQueue;
@end
@implementation NVDOfflineListener
@end

static int test_wave1(id<MTLDevice> device, id<MTLDevice> peer)
{
    id<MTLEvent> event = [device newEvent];
    id<MTLSharedEvent> shared = [device newSharedEvent];
    id<MTLFence> fence = [device newFence];
    event.label = @"producer";
    fence.label = @"encoder";
    shared.label = @"timeline";
    CHECK(event.device == device && [event.label isEqual:@"producer"] &&
          fence.device == device && [fence.label isEqual:@"encoder"] &&
          shared && shared.device == nil && shared.signaledValue == 0, "event/fence metadata");
    MTLSharedEventHandle *handle = [shared newSharedEventHandle];
    id<MTLSharedEvent> imported = [peer newSharedEventWithHandle:handle];
    CHECK(imported && [handle.label isEqual:@"timeline"] && ![imported waitUntilSignaledValue:1 timeoutMS:1],
          "shared handle import or timeout");
    static char key;
    dispatch_queue_t callbacks = dispatch_queue_create("org.nvdriver.test.events", DISPATCH_QUEUE_SERIAL);
    dispatch_queue_set_specific(callbacks, &key, &key, NULL);
    MTLSharedEventListener *listener = [[MTLSharedEventListener alloc] initWithDispatchQueue:callbacks];
    if (!listener) {
        NVDOfflineListener *offline = [NVDOfflineListener new];
        offline.dispatchQueue = callbacks;
        listener = (id)offline;
    }
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block NSUInteger delivered = 0;
    MTLSharedEventNotificationBlock notify = ^(id<MTLSharedEvent> e, uint64_t value) {
        delivered += (e == shared && value == 9 && dispatch_get_specific(&key) == &key) ? 1 : 100;
        dispatch_semaphore_signal(done);
    };
    [shared notifyListener:listener atValue:8 block:notify];
    imported.signaledValue = 4;
    dispatch_sync(callbacks, ^{});
    CHECK(!delivered && shared.signaledValue == 4, "premature event callback");
    id<MTLCommandQueue> q = [device newCommandQueue];
    id<MTLCommandBuffer> wait = [q commandBuffer], after = [q commandBuffer];
    id<MTLBuffer> output = [device newBufferWithLength:64 options:MTLResourceStorageModeShared];
    memset(output.contents, 0, 64);
    id<MTLBlitCommandEncoder> b = [wait blitCommandEncoder];
    [b fillBuffer:output range:NSMakeRange(0,4) value:1];
    [b updateFence:fence];
    [b endEncoding];
    [wait encodeWaitForEvent:event value:2];
    id<MTLComputeCommandEncoder> c = [wait computeCommandEncoder];
    [c waitForFence:fence];
    [c updateFence:fence];
    [c endEncoding];
    b = [wait blitCommandEncoder];
    [b waitForFence:fence];
    [b fillBuffer:output range:NSMakeRange(4,4) value:2];
    [b endEncoding];
    [wait encodeSignalEvent:shared value:9];
    [after encodeWaitForEvent:shared value:9];
    [wait commit];
    CHECK(![(id<NVDRenderBoxCommand>)after commitAndWaitUntilSubmitted],
          "buffer queued behind an event wait reported submission");
    uint8_t *out = output.contents;
    CHECK(out[0] == 1 && out[4] == 0 && shared.signaledValue == 4 &&
          after.status == MTLCommandBufferStatusCommitted, "event wait failed to split submission");
    id<MTLCommandBuffer> signal = [[device newCommandQueue] commandBuffer];
    [signal encodeSignalEvent:event value:2];
    [signal commit];
    CHECK([imported waitUntilSignaledValue:9 timeoutMS:2000] &&
          !dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 2*NSEC_PER_SEC)),
          "cross-queue wait did not resume");
    [after waitUntilCompleted];
    CHECK(wait.status == MTLCommandBufferStatusCompleted && after.status == MTLCommandBufferStatusCompleted &&
          out[4] == 2, "queued work failed to resume");
    imported.signaledValue = 3;
    [shared notifyListener:listener atValue:9 block:notify];
    CHECK(!dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 2*NSEC_PER_SEC)) &&
          delivered == 2 && shared.signaledValue == 9, "late or repeated notification");
    id<MTLCommandBuffer> foreign = [[peer newCommandQueue] commandBuffer];
    [foreign encodeSignalEvent:event value:3];
    [foreign encodeSignalEvent:shared value:11];
    [foreign commit];
    CHECK(foreign.status == MTLCommandBufferStatusError && shared.signaledValue == 9, "foreign event signaled");

    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
                                                                              width:4 height:4 mipmapped:YES];
    d.textureType = MTLTextureType2DArray;
    d.arrayLength = 2;
    d.storageMode = MTLStorageModeManaged;
    d.usage = MTLTextureUsageShaderRead | MTLTextureUsagePixelFormatView;
    id<MTLTexture> t = [device newTextureWithDescriptor:d];
    id<MTLTexture> v = [t newTextureViewWithPixelFormat:t.pixelFormat textureType:MTLTextureType2D
        levels:NSMakeRange(0,3) slices:NSMakeRange(1,1)];
    MTLTextureSwizzleChannels channels = MTLTextureSwizzleChannelsMake(MTLTextureSwizzleBlue,
        MTLTextureSwizzleGreen, MTLTextureSwizzleRed, MTLTextureSwizzleOne);
    id<MTLTexture> sub = [v newTextureViewWithPixelFormat:t.pixelFormat textureType:MTLTextureType2D
        levels:NSMakeRange(1,2) slices:NSMakeRange(0,1) swizzle:channels];
    id<MTLTexture> alias = [sub newTextureViewWithPixelFormat:MTLPixelFormatRGBA8Unorm_sRGB];
    CHECK(t && v.parentTexture == t && v.parentRelativeSlice == 1 && sub.parentTexture == v &&
          sub.parentRelativeLevel == 1 && sub.width == 2 && sub.mipmapLevelCount == 2 &&
          sub.swizzle.alpha == MTLTextureSwizzleOne && alias.rootResource == t &&
          ![v newTextureViewWithPixelFormat:MTLPixelFormatRGBA16Float] &&
          ![v newTextureViewWithPixelFormat:t.pixelFormat textureType:MTLTextureType2D
            levels:NSMakeRange(NSUIntegerMax,1) slices:NSMakeRange(0,1)], "texture view bounds/metadata");
    uint32_t marker = 0xdeb09a14, read = 0;
    [alias replaceRegion:MTLRegionMake2D(0,0,1,1) mipmapLevel:0 withBytes:&marker bytesPerRow:4];
    [t getBytes:&read bytesPerRow:4 bytesPerImage:0 fromRegion:MTLRegionMake2D(0,0,1,1) mipmapLevel:1 slice:1];
    CHECK(read == marker, "nested view did not alias parent");
    id<MTLBuffer> input = [device newBufferWithLength:128 options:MTLResourceStorageModeShared];
    memset(input.contents, 0, 128);
    memset(output.contents, 0x55, 64);
    d.textureType = MTLTextureType2D;
    d.width = d.height = 2;
    d.arrayLength = 1;
    d.mipmapLevelCount = 2;
    id<MTLTexture> copy = [device newTextureWithDescriptor:d];
    id<MTLCommandBuffer> cb = [q commandBuffer];
    b = [cb blitCommandEncoder];
    for (NSUInteger i = 0; i < 4; i++)
        [b fillBuffer:input range:NSMakeRange(8 + 28*i,16) value:(uint8_t)(i * 20)];
    MTLOrigin zero = MTLOriginMake(0,0,0);
    [b copyFromBuffer:input sourceOffset:8 sourceBytesPerRow:28 sourceBytesPerImage:0
        sourceSize:MTLSizeMake(4,4,1) toTexture:v destinationSlice:0 destinationLevel:0 destinationOrigin:zero];
    [b generateMipmapsForTexture:v];
    [b copyFromTexture:v toTexture:copy];
    [b copyFromTexture:copy sourceSlice:0 sourceLevel:0 sourceOrigin:zero sourceSize:MTLSizeMake(2,2,1)
        toBuffer:output destinationOffset:4 destinationBytesPerRow:16 destinationBytesPerImage:0 options:0];
    [b synchronizeTexture:t slice:1 level:1];
    [b synchronizeResource:output];
    [b endEncoding];
    CHECK(out[4] == 0x55, "blit ran at encode time");
    [cb commit];
    [cb waitUntilCompleted];
    [copy getBytes:&read bytesPerRow:4 fromRegion:MTLRegionMake2D(0,0,1,1) mipmapLevel:1];
    CHECK(cb.status == MTLCommandBufferStatusCompleted && out[4] == 10 && out[11] == 10 &&
          out[12] == 0x55 && out[20] == 50 && out[27] == 50 && read == 0x1e1e1e1e,
          "padded roundtrip, mip averaging or matching mip selection");
    [t getBytes:&read bytesPerRow:4 bytesPerImage:0 fromRegion:MTLRegionMake2D(0,0,1,1) mipmapLevel:1 slice:0];
    CHECK(read == 0, "unrelated slice changed");
    cb = [q commandBuffer];
    b = [cb blitCommandEncoder];
    [b fillBuffer:output range:NSMakeRange(0,4) value:0];
    [b copyFromTexture:copy sourceSlice:0 sourceLevel:0 sourceOrigin:zero sourceSize:MTLSizeMake(2,2,1)
        toBuffer:output destinationOffset:0 destinationBytesPerRow:NSUIntegerMax destinationBytesPerImage:0];
    [b endEncoding];
    [cb commit];
    CHECK(cb.status == MTLCommandBufferStatusError && out[0] == 0x55, "overflowing pitch partially executed");

    // Image stride is independent of row stride. Stage the upload through
    // private storage to exercise the backend-to-host submission boundary.
    MTLTextureDescriptor *volume = [MTLTextureDescriptor new];
    volume.textureType = MTLTextureType3D;
    volume.pixelFormat = MTLPixelFormatR8Unorm;
    volume.width = volume.height = volume.depth = 2;
    id<MTLTexture> voxels = [device newTextureWithDescriptor:volume];
    id<MTLBuffer> gpu = [device newBufferWithLength:64 options:MTLResourceStorageModePrivate];
    uint8_t *in = input.contents;
    for (unsigned i = 0; i < 64; i++) in[i] = (uint8_t)i;
    memset(out, 0xaa, 64);
    cb = [q commandBuffer];
    b = [cb blitCommandEncoder];
    [b copyFromBuffer:input sourceOffset:0 toBuffer:gpu destinationOffset:0 size:64];
    [b copyFromBuffer:gpu sourceOffset:4 sourceBytesPerRow:8 sourceBytesPerImage:24 sourceSize:MTLSizeMake(2,2,2)
        toTexture:voxels destinationSlice:0 destinationLevel:0 destinationOrigin:zero options:MTLBlitOptionNone];
    [b copyFromTexture:voxels sourceSlice:0 sourceLevel:0 sourceOrigin:zero sourceSize:MTLSizeMake(2,2,2)
        toBuffer:output destinationOffset:0 destinationBytesPerRow:4 destinationBytesPerImage:16];
    [b endEncoding];
    [cb commit];
    [cb waitUntilCompleted];
    CHECK(cb.status == MTLCommandBufferStatusCompleted && out[0] == 4 && out[5] == 13 &&
          out[16] == 28 && out[21] == 37 && out[2] == 0xaa && out[22] == 0xaa, "3D blit or image padding");

    d.pixelFormat = MTLPixelFormatDepth32Float_Stencil8;
    d.mipmapLevelCount = 1;
    d.usage = MTLTextureUsageRenderTarget;
    d.storageMode = MTLStorageModePrivate;
    id<MTLTexture> zs = [device newTextureWithDescriptor:d];
    float depth[] = {0, 0.25f, 0.5f, 1};
    uint8_t stencil[] = {8, 3, 2, 1};
    memcpy(input.contents, depth, sizeof(depth));
    memcpy((uint8_t *)input.contents + 16, stencil, sizeof(stencil));
    cb = [q commandBuffer];
    b = [cb blitCommandEncoder];
    for (unsigned pass = 0; pass < 2; pass++) {
        for (unsigned aspect = 0; aspect < 2; aspect++) {
            NSUInteger offset = aspect ? 16 : 0, row = aspect ? 2 : 8;
            MTLBlitOption opt = aspect ? MTLBlitOptionStencilFromDepthStencil : MTLBlitOptionDepthFromDepthStencil;
            if (!pass)
                [b copyFromBuffer:input sourceOffset:offset sourceBytesPerRow:row sourceBytesPerImage:0
                    sourceSize:MTLSizeMake(2,2,1) toTexture:zs destinationSlice:0 destinationLevel:0
                    destinationOrigin:zero options:opt];
            else
                [b copyFromTexture:zs sourceSlice:0 sourceLevel:0 sourceOrigin:zero sourceSize:MTLSizeMake(2,2,1)
                    toBuffer:output destinationOffset:offset destinationBytesPerRow:row destinationBytesPerImage:0
                    options:opt];
        }
    }
    [b endEncoding];
    [cb commit];
    [cb waitUntilCompleted];
    CHECK(cb.status == MTLCommandBufferStatusCompleted && !memcmp(input.contents, output.contents, 20),
          "packed depth and stencil blits must preserve the other aspect");

    SEL tiled = @selector(newTiledTextureWithBytesNoCopy:length:descriptor:offset:bytesPerRow:);
    Method apple = class_getInstanceMethod(NSClassFromString(@"MTLIOAccelDevice"), tiled);
    Method plugin = class_getInstanceMethod([device class], tiled);
    CHECK(apple && plugin && !strcmp(method_getTypeEncoding(apple), method_getTypeEncoding(plugin)) &&
          ![(id<NVDTestDeviceIntrospect>)device newTiledTextureWithBytesNoCopy:input.contents
                length:input.length descriptor:d offset:0 bytesPerRow:16], "tiled import fallback ABI");
    printf("  PASS: event timelines, callbacks, fences, views, mip blits, padded 3D copies, depth/stencil and tiled import SPI\n");
    return EXIT_SUCCESS;
}

static BOOL matchesMetalMethod(id object, Protocol *protocol, SEL sel)
{
    Method method = class_getInstanceMethod([object class], sel);
    const char *types = protocol_getMethodDescription(protocol, sel, YES, YES).types;
    if (!types) types = protocol_getMethodDescription(protocol, sel, NO, YES).types;
    return method && types && !strcmp(method_getTypeEncoding(method), types) &&
           method_getImplementation(method) && [object methodForSelector:sel] == method_getImplementation(method);
}

@protocol NVDArchiveProbe <MTLBinaryArchive>
@property (readonly) NSUInteger options;
- (NSArray<NSString *> *)keys;
@end

static int test_binary_archives(NVDMTLDevice *device)
{
    SEL factory = @selector(newBinaryArchiveWithDescriptor:error:);
    CHECK(matchesMetalMethod(device, objc_getProtocol("MTLDeviceSPI"), factory) &&
          [device methodForSelector:factory] != class_getMethodImplementation(NSClassFromString(@"_MTLDevice"), factory),
          "archive factory inherited from Metal");
    MTLBinaryArchiveDescriptor *d = [MTLBinaryArchiveDescriptor new];
    NSError *error = nil;
    id<NVDArchiveProbe> archive = (id)[device newBinaryArchiveWithDescriptor:d error:&error];
    Class cls = NSClassFromString(@"NVDMTLBinaryArchive");
    CHECK([archive isMemberOfClass:cls] && [archive conformsToProtocol:@protocol(MTLBinaryArchive)] &&
          archive.device == device && !archive.options && !archive.keys.count && !error, "empty NVD archive");
    NSMutableString *label = [@"cache" mutableCopy];
    archive.label = label;
    [label appendString:@" changed"];
    CHECK([archive.label isEqual:@"cache"], "archive did not copy its label");
    id<NVDArchiveProbe> second = (id)[device newBinaryArchiveWithDescriptor:d options:7 error:&error];
    CHECK([second isMemberOfClass:cls] && second.options == 7 && !error, "options factory failed");
    NSURL *url = [NSFileManager.defaultManager.temporaryDirectory
                  URLByAppendingPathComponent:NSUUID.UUID.UUIDString];
    @try {
        CHECK([archive serializeToURL:url error:&error], "serialize empty archive");
        d.url = url;
        CHECK([[device newBinaryArchiveWithDescriptor:d error:&error] isMemberOfClass:cls] && !error,
              "reopen empty archive");
        // RB::FunctionLibrary on 25G342 keeps the library it loaded before
        // attempting to open the optional archive (RenderBox +0x6b5c5).
        id<MTLLibrary> library = [device newLibraryWithSource:
            @"#include <metal_stdlib>\nusing namespace metal;\n"
             "kernel void write_one(device uint *out [[buffer(0)]]) { out[0] = 1; }\n"
             "vertex float4 position(uint i [[vertex_id]]) { return float4(float(i), 0, 0, 1); }\n"
             "fragment float4 color() { return float4(1); }\n" options:nil error:&error];
        CHECK(library && !error, "archive fallback library: %s", error.localizedDescription.UTF8String);
        NSData *foreign = [@"foreign archive, no NVD header" dataUsingEncoding:NSUTF8StringEncoding];
        CHECK([foreign writeToURL:url atomically:YES], "create foreign archive");
        NSURL *rb = [NSURL fileURLWithPath:@"/System/Library/PrivateFrameworks/RenderBox.framework/Resources/archive.metallib"];
        BOOL shipped = [rb checkResourceIsReachableAndReturnError:nil];
        for (NSURL *file in (shipped ? @[url, rb] : @[url])) {
            d.url = file;
            for (int spi = 0; spi < 2; ++spi) {
                error = nil;
                id<MTLBinaryArchive> result = spi ? [device newBinaryArchiveWithDescriptor:d options:1 error:&error]
                                                  : [device newBinaryArchiveWithDescriptor:d error:&error];
                CHECK(!result && [error.domain isEqual:MTLBinaryArchiveDomain] &&
                      error.code == MTLBinaryArchiveErrorInvalidFile && error.localizedDescription.length,
                      "foreign archive did not produce InvalidFile");
            }
            CHECK(![device newBinaryArchiveWithDescriptor:d error:nil], "foreign archive without error pointer");
        }
        CHECK([[NSData dataWithContentsOfURL:url] isEqual:foreign], "foreign archive modified");
        if (shipped) puts("  PASS: RenderBox archive.metallib rejected by both factories without abort");
        error = nil;
        MTLComputePipelineDescriptor *compute = [MTLComputePipelineDescriptor new];
        compute.computeFunction = [library newFunctionWithName:@"write_one"];
        compute.binaryArchives = @[archive];
        CHECK([archive addComputePipelineFunctionsWithDescriptor:compute error:&error], "archive compute: %s",
              error.localizedDescription.UTF8String);
        MTLFunctionDescriptor *fn = [MTLFunctionDescriptor functionDescriptor];
        fn.name = @"write_one";
        CHECK([archive addFunctionWithDescriptor:fn library:library error:&error] && archive.keys.count == 1,
              "archive duplicate function");
        MTLRenderPipelineDescriptor *render = [MTLRenderPipelineDescriptor new];
        render.vertexFunction = [library newFunctionWithName:@"position"];
        render.fragmentFunction = [library newFunctionWithName:@"color"];
        render.colorAttachments[0].pixelFormat = MTLPixelFormatRGBA8Unorm;
        CHECK([device newRenderPipelineStateWithDescriptor:render error:&error] && !error,
              "render fallback: %s", error.localizedDescription.UTF8String);
        CHECK([archive addRenderPipelineFunctionsWithDescriptor:render error:&error] && archive.keys.count == 3,
              "archive render: %s", error.localizedDescription.UTF8String);
        CHECK([archive serializeToURL:url error:&error], "serialize populated archive");
        d.url = url;
        id<NVDArchiveProbe> reopened = (id)[device newBinaryArchiveWithDescriptor:d options:0 error:&error];
        CHECK(reopened && !error && [[NSSet setWithArray:archive.keys] isEqual:[NSSet setWithArray:reopened.keys]],
              "archive contents changed after reopening");
        render.binaryArchives = @[reopened];
        CHECK([device newRenderPipelineStateWithDescriptor:render error:&error] && !error,
              "render with reopened archive: %s", error.localizedDescription.UTF8String);
        CHECK(![archive addTileRenderPipelineFunctionsWithDescriptor:[MTLTileRenderPipelineDescriptor new] error:&error]
              && [error.domain isEqual:MTLBinaryArchiveDomain] && error.code == MTLBinaryArchiveErrorCompilationFailure,
              "unsupported tile pipeline");
        NSData *data = [NSData dataWithContentsOfURL:url];
        CHECK([[data subdataWithRange:NSMakeRange(0, data.length / 2)] writeToURL:url atomically:YES] &&
              ![device newBinaryArchiveWithDescriptor:d error:&error] && error.code == MTLBinaryArchiveErrorInvalidFile,
              "truncated NVD archive");
        d.url = [NSURL URLWithString:@"https://example.invalid/foreign.metallib"];
        error = nil;
        CHECK(![device newBinaryArchiveWithDescriptor:d error:&error] &&
              [error.domain isEqual:MTLBinaryArchiveDomain] && error.code == MTLBinaryArchiveErrorInvalidFile,
              "non-file archive URL");
    } @finally {
        [NSFileManager.defaultManager removeItemAtURL:url error:nil];
    }
    puts("  PASS: NVD binary archive creation, foreign file fallback, shader additions and round trip");
    return EXIT_SUCCESS;
}

static int test_resource_spi(id<MTLDevice> device)
{
    id<NVDTestDeviceIntrospect> spi = (id)device;
    MTLTextureDescriptor *d = [MTLTextureDescriptor
        texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm width:8 height:2 mipmapped:NO];
    d.storageMode = MTLStorageModeShared;
    d.allowGPUOptimizedContents = NO;
    CHECK([spi linearTextureAlignmentBytes] == 128 && [spi deviceLinearTextureAlignmentBytes] == 128 &&
          [spi deviceLinearReadOnlyTextureAlignmentBytes] == 128 &&
          [device minimumTextureBufferAlignmentForPixelFormat:d.pixelFormat] == 128 &&
          matchesMetalMethod(device, objc_getProtocol("MTLDeviceSPI"), @selector(newBufferWithIOSurface:)) &&
          ![spi newBufferWithIOSurface:NULL], "compositor device alignment or IOSurface SPI");
    id<NVDCompositorBuffer> b = (id)[device newBufferWithLength:512 options:MTLResourceStorageModeShared];
    id<NVDCompositorTexture> t = (id)[device newTextureWithDescriptor:d];
    CHECK(b && t, "resource test allocation failed");
    for (id<NVDResourceAnnotationSPI> r in @[b, t]) {
        SEL selectors[] = { @selector(setPurgeableState:), @selector(isPurgeable), @selector(isComplete),
            @selector(waitUntilComplete), @selector(isWriteComplete), @selector(setOwnerWithIdentity:),
            @selector(unfilteredResourceOptions), @selector(doesAliasResource:),
            @selector(doesAliasAnyResources:count:), @selector(doesAliasAllResources:count:) };
        for (NSUInteger i = 0; i < sizeof(selectors) / sizeof(selectors[0]); i++)
            CHECK(matchesMetalMethod(r, objc_getProtocol("MTLResourceSPI"), selectors[i]),
                  "resource ABI mismatch for %s", sel_getName(selectors[i]));
        CHECK([r resourceSize] == r.allocatedSize && [r unfilteredResourceOptions] == r.resourceOptions &&
              [r isComplete] && [r isWriteComplete] && [r setOwnerWithIdentity:MACH_PORT_NULL] == KERN_NOT_SUPPORTED,
              "resource metadata or ownership");
        [r waitUntilComplete];
        CHECK(![r isPurgeable] && [r setPurgeableState:MTLPurgeableStateVolatile] == MTLPurgeableStateNonVolatile &&
              [r isPurgeable] && [r setPurgeableState:MTLPurgeableStateKeepCurrent] == MTLPurgeableStateVolatile &&
              [r setPurgeableState:MTLPurgeableStateNonVolatile] == MTLPurgeableStateVolatile &&
              [r setPurgeableState:MTLPurgeableStateKeepCurrent] == MTLPurgeableStateNonVolatile,
              "RenderBox set_volatile transition or query");
        CHECK([r setPurgeableState:MTLPurgeableStateEmpty] == MTLPurgeableStateNonVolatile &&
              [r isPurgeable] && [r setPurgeableState:(MTLPurgeableState)0] == MTLPurgeableStateEmpty &&
              [r setPurgeableState:MTLPurgeableStateNonVolatile] == MTLPurgeableStateEmpty && ![r isPurgeable],
              "explicit empty or invalid purge state");
    }
    id<NVDCompositorTexture> a = (id)[b newLinearTextureWithDescriptor:d offset:0 bytesPerRow:128 bytesPerImage:256];
    id<MTLTexture> other = [b newTiledTextureWithDescriptor:d offset:256 bytesPerRow:128];
    CHECK(a && other && ![b iosurface] && b.sparseBufferTier == MTLBufferSparseTierNone &&
          ![b newLinearTextureWithDescriptor:d offset:0 bytesPerRow:128 bytesPerImage:255] &&
          ![b newTiledTextureWithDescriptor:d offset:384 bytesPerRow:128], "buffer texture layout validation");
    id<MTLTexture> view = [[a newTextureViewWithPixelFormat:d.pixelFormat] newTextureViewWithPixelFormat:d.pixelFormat];
    id<MTLResource> list[] = {view, other};
    CHECK(view && [b doesAliasAllResources:list count:2] && [a doesAliasAnyResources:list count:2] &&
          ![a doesAliasAllResources:list count:2] && ![t doesAliasAnyResources:list count:2],
          "overlapping and disjoint buffer slices");
    CHECK([view setPurgeableState:MTLPurgeableStateVolatile] == MTLPurgeableStateNonVolatile &&
          [b isPurgeable] && ![t isPurgeable] &&
          [other setPurgeableState:MTLPurgeableStateNonVolatile] == MTLPurgeableStateVolatile,
          "nested view did not share buffer purge state");
    d.allowGPUOptimizedContents = YES;
    d.mipmapLevelCount = 2;
    id<MTLTexture> mip = [device newTextureWithDescriptor:d];
    id<MTLTexture> mipView = [mip newTextureViewWithPixelFormat:d.pixelFormat];
    CHECK(mipView.allowGPUOptimizedContents && !view.allowGPUOptimizedContents &&
          [mip setPurgeableState:MTLPurgeableStateEmpty] == MTLPurgeableStateNonVolatile &&
          [mipView setPurgeableState:MTLPurgeableStateNonVolatile] == MTLPurgeableStateEmpty,
          "texture view lost parent metadata or purge state");
    for (id<NVDCompositorTexture> tex in @[t, view, mipView]) {
        CHECK(![tex isCompressed] && tex.compressionType == MTLTextureCompressionTypeLossless &&
              ![tex compressionFootprint] && !tex.isSparse && tex.sparseTextureTier == MTLTextureSparseTierNone &&
              ![tex sparseSurfaceDefaultValue] && !tex.tailSizeInBytes && tex.firstMipmapInTail == tex.mipmapLevelCount &&
              ![tex rotation] && tex.gpuResourceID._impl != 0 && !tex.shareable && ![tex newSharedTextureHandle] &&
              !tex.remoteStorageTexture && ![tex newRemoteTextureViewForDevice:device], "texture metadata or sharing");
        [tex didModifyData];
    }
    puts("  PASS: RenderBox purge transitions, nested views, resource aliases and compositor SPI");
    return EXIT_SUCCESS;
}

static int test_renderbox(id<MTLCommandQueue> queue, MTLRenderPassDescriptor *pass, id<MTLBuffer> backing)
{
    // In cache order, RenderBox 7.4.25 +0x614a. Check real methods and
    // ABI since an Objective-C forwarding trampoline can also be non-null.
    SEL renderSelectors[] = {
        @selector(drawPrimitives:vertexStart:vertexCount:instanceCount:),
        @selector(drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:instanceCount:),
        @selector(setScissorRect:), @selector(setRenderPipelineState:),
        @selector(setDepthStencilState:), @selector(setStencilReferenceValue:),
        @selector(setVertexBytes:length:atIndex:), @selector(setVertexBuffer:offset:atIndex:),
        @selector(setVertexBufferOffset:atIndex:), @selector(setFragmentBytes:length:atIndex:),
        @selector(setFragmentBuffer:offset:atIndex:), @selector(setFragmentBufferOffset:atIndex:),
        @selector(setFragmentTexture:atIndex:), @selector(setFragmentSamplerState:atIndex:),
        @selector(memoryBarrierWithScope:afterStages:beforeStages:)
    };
    Protocol *render = objc_getProtocol("MTLRenderCommandEncoderSPI");
    Protocol *command = objc_getProtocol("MTLCommandBufferSPI");
    SEL combined = NSSelectorFromString(@"setFragmentTexture:atTextureIndex:samplerState:atSamplerIndex:");
    SEL noCopy = @selector(newTextureWithBytesNoCopy:length:descriptor:deallocator:);
    CHECK(matchesMetalMethod(queue.device, objc_getProtocol("MTLDeviceSPI"), noCopy), "no-copy texture ABI");
    __block BOOL released = NO;
    MTLTextureDescriptor *desc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
        width:4 height:2 mipmapped:NO];
    id<MTLTexture> imported = [(id<NVDTestDeviceIntrospect>)queue.device newTextureWithBytesNoCopy:backing.contents
        length:backing.length descriptor:desc deallocator:^(void *bytes, NSUInteger length) {
            (void)bytes; (void)length; released = YES;
        }];
    CHECK(!imported && !released, "failed texture import took ownership");

    SEL scissor = @selector(setScissorRect:);
    typedef void (*SetScissor)(id, SEL, MTLScissorRect);
    enum { MissingColor, MultipleTargets, BadScissor, UnsupportedTable, UnboundOffset, BadTexture, BadSampler, CaseCount };
    for (unsigned i = 0; i < CaseCount; ++i) {
        id<NVDRenderBoxCommand> cb = (id)[queue commandBuffer];
        CHECK(matchesMetalMethod(cb, command, @selector(commitAndWaitUntilSubmitted)) &&
              matchesMetalMethod(cb, command, @selector(debugCommandEncoder)) && ![cb debugCommandEncoder],
              "command buffer SPI mismatch");
        // A later rejected pass must also suppress an earlier valid clear.
        id<MTLRenderCommandEncoder> clear = [cb renderCommandEncoderWithDescriptor:pass];
        CHECK(clear, "could not encode initial clear");
        [clear endEncoding];
        MTLRenderPassDescriptor *d = [pass copy];
        if (i == MissingColor) d.colorAttachments[0].texture = nil;
        if (i == MultipleTargets) d.colorAttachments[1].texture = pass.colorAttachments[0].texture;
        id<MTLRenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:d];
        CHECK(enc && enc.device == queue.device, "invalid RenderBox encoder for case %u", i);
        for (unsigned j = 0; j < sizeof(renderSelectors) / sizeof(renderSelectors[0]); ++j)
            CHECK(matchesMetalMethod(enc, render, renderSelectors[j]),
                  "missing or incompatible RenderBox IMP for %s", sel_getName(renderSelectors[j]));
        CHECK(matchesMetalMethod(enc, render, combined) &&
              matchesMetalMethod(enc, render, @selector(setFragmentVisibleFunctionTable:atBufferIndex:)),
              "direct fragment binding ABI mismatch");
        SetScissor setScissor = (SetScissor)[(id)enc methodForSelector:scissor];
        setScissor(enc, scissor, (MTLScissorRect){0, 0, i == BadScissor ? 5 : 1, 1});
        [enc setDepthStencilState:nil];
        [enc setStencilReferenceValue:3];
        if (i == UnsupportedTable) [enc setFragmentVisibleFunctionTable:(id)backing atBufferIndex:0];
        if (i == UnboundOffset) {
            [enc setFragmentBuffer:backing offset:0 atIndex:2];
            [enc setFragmentVisibleFunctionTable:nil atBufferIndex:2];
            [enc setFragmentBufferOffset:0 atIndex:2]; // now unbound
        }
        if (i == BadTexture || i == BadSampler) {
            typedef void (*SetPair)(id, SEL, id<MTLTexture>, NSUInteger, id<MTLSamplerState>, NSUInteger);
            SetPair setPair = (SetPair)[(id)enc methodForSelector:combined];
            setPair(enc, combined, nil, i == BadTexture ? NVD_MAX_TEXTURE_BINDINGS : 0,
                    nil, i == BadSampler ? NVD_MAX_SAMPLER_BINDINGS : 0);
        }
        [enc endEncoding];
        CHECK(![cb commitAndWaitUntilSubmitted] && cb.status == MTLCommandBufferStatusError && cb.error &&
              ((uint8_t *)backing.contents)[0] == 0xa5, "RenderBox case %u submitted partial work", i);
    }
    puts("  PASS: RenderBox 15 cached IMPs, direct scissor call, atomic rejection and optional SPI");
    return EXIT_SUCCESS;
}

static int test_compositor_spi(Class deviceClass, id<MTLDevice> foreignDevice)
{
    id<MTLDevice> device = [(id)deviceClass newOfflineRmapiDevice];
    CHECK(device, "compositor mock device creation failed");
    id<NVDCompositorQueueSPI> queue = (id)[device newCommandQueue];
    CHECK(queue && [queue respondsToSelector:@selector(setCompletionQueue:)], "missing completion-queue SPI");
    Method expected = class_getInstanceMethod(NSClassFromString(@"MTLIOAccelCommandQueue"), @selector(setCompletionQueue:));
    Method actual = class_getInstanceMethod([queue class], @selector(setCompletionQueue:));
    CHECK(expected && actual && !strcmp(method_getTypeEncoding(expected), method_getTypeEncoding(actual)),
          "completion-queue ABI mismatch");
    static char queueKey;
    dispatch_queue_t callbacks = dispatch_queue_create("org.nvdriver.test.compositor-completion", DISPATCH_QUEUE_SERIAL);
    dispatch_queue_set_specific(callbacks, &queueKey, &queueKey, NULL);
    [queue setCompletionQueue:callbacks];
    id<MTLCommandQueue> peer = [device newCommandQueueWithMaxCommandBufferCount:2];
    queue.label = @"SkyLight";
    peer.label = @"RenderBox";
    CHECK(peer && peer != queue && [queue.label isEqual:@"SkyLight"] && [peer.label isEqual:@"RenderBox"],
          "logical command queues shared their identity or label");

    __block BOOL peerCompleted = NO;
    id<MTLCommandBuffer> peerCommand = [peer commandBuffer];
    [peerCommand addCompletedHandler:^(id<MTLCommandBuffer> buffer) {
        peerCompleted = buffer.commandQueue == peer && !dispatch_get_specific(&queueKey);
    }];
    CHECK([(id<NVDRenderBoxCommand>)peerCommand commitAndWaitUntilSubmitted], "peer submission failed");
    CHECK(peerCompleted, "peer inherited another queue's completion dispatch queue");
    dispatch_semaphore_t finished = dispatch_semaphore_create(0);
    __block unsigned callbackStage = 0;
    id<MTLCommandBuffer> command = [queue commandBuffer];
    [command addScheduledHandler:^(id<MTLCommandBuffer> buffer) {
        callbackStage = dispatch_get_specific(&queueKey) == &queueKey &&
            buffer.status >= MTLCommandBufferStatusScheduled ? 1 : 100;
    }];
    [command addCompletedHandler:^(id<MTLCommandBuffer> buffer) {
        callbackStage = callbackStage == 1 && dispatch_get_specific(&queueKey) == &queueKey &&
            buffer.status == MTLCommandBufferStatusCompleted ? 2 : 101;
        dispatch_semaphore_signal(finished);
    }];
    [command commit];
    [command waitUntilCompleted];
    CHECK(dispatch_semaphore_wait(finished, dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC)) == 0 && callbackStage == 2,
          "callbacks did not execute in order on the requested completion queue");
    [queue setCompletionQueue:nil];
    __block BOOL synchronous = NO;
    command = [queue commandBuffer];
    [command addCompletedHandler:^(id<MTLCommandBuffer> buffer) {
        synchronous = buffer.status == MTLCommandBufferStatusCompleted && !dispatch_get_specific(&queueKey);
    }];
    [command commit];
    CHECK(synchronous, "clearing the completion queue did not restore synchronous callbacks");

    MTLDepthStencilDescriptor *descriptor = [MTLDepthStencilDescriptor new];
    descriptor.label = @"Color pass";
    descriptor.depthCompareFunction = MTLCompareFunctionAlways;
    id<MTLDepthStencilState> disabled = [device newDepthStencilStateWithDescriptor:descriptor];
    CHECK(disabled && disabled.device == device && [disabled.label isEqualToString:@"Color pass"],
          "disabled depth/stencil state metadata mismatch");
    descriptor.label = @"Changed descriptor";
    CHECK([disabled.label isEqualToString:@"Color pass"], "depth/stencil state did not snapshot its label");
    for (MTLCompareFunction compare = MTLCompareFunctionNever; compare <= MTLCompareFunctionAlways; compare++) {
        descriptor.depthCompareFunction = compare;
        NVDMTLDepthStencilState *state = (id)[device newDepthStencilStateWithDescriptor:descriptor];
        CHECK(state && state.depthCompareFunction == compare && !state.depthWriteEnabled,
              "depth compare %lu was rejected or lost", (unsigned long)compare);
    }
    descriptor.depthCompareFunction = MTLCompareFunctionLessEqual;
    descriptor.depthWriteEnabled = YES;
    MTLStencilDescriptor *front = [MTLStencilDescriptor new];
    front.stencilCompareFunction = MTLCompareFunctionEqual;
    front.stencilFailureOperation = MTLStencilOperationZero;
    front.depthFailureOperation = MTLStencilOperationIncrementClamp;
    front.depthStencilPassOperation = MTLStencilOperationReplace;
    front.readMask = 0x55;
    front.writeMask = 0xaa;
    descriptor.frontFaceStencil = front;
    MTLStencilDescriptor *back = [MTLStencilDescriptor new];
    back.stencilCompareFunction = MTLCompareFunctionNotEqual;
    back.stencilFailureOperation = MTLStencilOperationInvert;
    back.depthFailureOperation = MTLStencilOperationDecrementClamp;
    back.depthStencilPassOperation = MTLStencilOperationDecrementWrap;
    back.readMask = 0xf0;
    back.writeMask = 0x0f;
    descriptor.backFaceStencil = back;
    NVDMTLDepthStencilState *enabled = (id)[device newDepthStencilStateWithDescriptor:descriptor];
    CHECK(enabled && enabled.device == device, "depth writes with two-sided stencil rejected");
    descriptor.depthWriteEnabled = NO;
    descriptor.depthCompareFunction = MTLCompareFunctionNever;
    descriptor.frontFaceStencil.readMask = 0;
    descriptor.backFaceStencil.depthStencilPassOperation = MTLStencilOperationKeep;
    CHECK(enabled.depthWriteEnabled && enabled.depthCompareFunction == MTLCompareFunctionLessEqual,
          "depth settings changed after descriptor mutation");
    MTLStencilDescriptor *f = enabled.frontFaceStencil, *b = enabled.backFaceStencil;
    CHECK(f.stencilCompareFunction == front.stencilCompareFunction &&
          f.stencilFailureOperation == front.stencilFailureOperation &&
          f.depthFailureOperation == front.depthFailureOperation &&
          f.depthStencilPassOperation == front.depthStencilPassOperation &&
          f.readMask == 0x55 && f.writeMask == 0xaa, "front stencil snapshot mismatch");
    CHECK(b.stencilCompareFunction == back.stencilCompareFunction &&
          b.stencilFailureOperation == back.stencilFailureOperation &&
          b.depthFailureOperation == back.depthFailureOperation &&
          b.depthStencilPassOperation == MTLStencilOperationDecrementWrap &&
          b.readMask == 0xf0 && b.writeMask == 0x0f, "back stencil snapshot mismatch");

    id<MTLBuffer> backing = [device newBufferWithLength:256 options:MTLResourceStorageModeShared];
    MTLTextureDescriptor *textureDescriptor = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
        width:4 height:2 mipmapped:NO];
    textureDescriptor.usage = MTLTextureUsageRenderTarget;
    id<MTLTexture> target = [backing newTextureWithDescriptor:textureDescriptor offset:0 bytesPerRow:128];
    CHECK(target && backing.contents, "compositor color target creation failed");
    Protocol *resourceSPI = objc_getProtocol("MTLResourceSPI");
    SEL selectors[] = { @selector(setResponsibleProcess:), @selector(responsibleProcess), @selector(setLabel:) };
    for (id resource in @[backing, target]) {
        for (unsigned i = 0; i < sizeof(selectors) / sizeof(selectors[0]); ++i) {
            SEL sel = selectors[i];
            Method method = class_getInstanceMethod([resource class], sel);
            const char *types = protocol_getMethodDescription(resourceSPI, sel, YES, YES).types;
            CHECK(method && types && !strcmp(method_getTypeEncoding(method), types),
                  "resource SPI ABI mismatch for %s", sel_getName(sel));
        }
    }
    id<NVDResourceAnnotationSPI> bufferSPI = (id)backing, textureSPI = (id)target;
    bufferSPI.responsibleProcess = 17;
    bufferSPI.label = @"backing";
    textureSPI.responsibleProcess = 1234;
    textureSPI.label = @"surface";
    CHECK(bufferSPI.responsibleProcess == 17 && textureSPI.responsibleProcess == 1234 &&
          [bufferSPI.label isEqual:@"backing"] && [textureSPI.label isEqual:@"surface"],
          "SkyLight annotations lost or shared between aliased resources");
    textureSPI.responsibleProcess = 0;
    CHECK(textureSPI.responsibleProcess == 0 && bufferSPI.responsibleProcess == 17,
          "resetting texture PID affected backing storage");
    printf("  PASS: SkyLight resource SPI ABI, independent buffer and texture annotations\n");
    memset(backing.contents, 0xa5, backing.length);
    MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
    pass.colorAttachments[0].texture = target;
    pass.colorAttachments[0].loadAction = MTLLoadActionClear;
    pass.colorAttachments[0].storeAction = MTLStoreActionStore;
    pass.colorAttachments[0].clearColor = MTLClearColorMake(1, 0, 0, 1);
    command = [queue commandBuffer];
    id<MTLRenderCommandEncoder> encoder = [command renderCommandEncoderWithDescriptor:pass];
    CHECK(encoder, "compositor render encoder creation failed");
    [encoder setFragmentVisibleFunctionTable:nil atBufferIndex:0];
    id<MTLFence> passFence = [device newFence];
    [encoder waitForFence:passFence beforeStages:MTLRenderStageVertex];
    [encoder setDepthStencilState:disabled];
    [encoder setStencilReferenceValue:3];
    [encoder setDepthStencilState:enabled];
    [encoder setStencilFrontReferenceValue:1 backReferenceValue:2];
    [encoder updateFence:passFence afterStages:MTLRenderStageFragment];
    [encoder setDepthStencilState:nil];
    [encoder endEncoding];
    [command commit];
    CHECK(command.status == MTLCommandBufferStatusCompleted, "depth/stencil binding rejected a color pass");
    for (unsigned y = 0; y < 2; y++) {
        const uint8_t *row = (const uint8_t *)backing.contents + y * 128;
        for (unsigned x = 0; x < 4; x++)
            CHECK(row[x*4] == 255 && row[x*4+1] == 0 && row[x*4+2] == 0 && row[x*4+3] == 255,
                  "depth/stencil state affected a color-only clear");
        for (unsigned x = 16; x < 128; x++) CHECK(row[x] == 0xa5, "color pass changed row padding");
    }
    id<MTLDepthStencilState> foreign = [foreignDevice newDepthStencilStateWithDescriptor:descriptor];
    CHECK(foreign, "foreign depth/stencil state creation failed");
    memset(backing.contents, 0xa5, backing.length);
    command = [queue commandBuffer];
    encoder = [command renderCommandEncoderWithDescriptor:pass];
    [encoder setDepthStencilState:foreign];
    [encoder endEncoding];
    [command commit];
    CHECK(command.status == MTLCommandBufferStatusError && ((const uint8_t *)backing.contents)[0] == 0xa5,
          "foreign depth/stencil state was accepted or partially cleared the target");
    if (test_renderbox(peer, pass, backing)) return EXIT_FAILURE;
    printf("  compositor SPI: callback queue/order/reset, depth/stencil snapshots, color pass and foreign state rejection passed\n");
    return EXIT_SUCCESS;
}

static int
compile_and_verify_msl_kernel(id<MTLDevice> device,
                              nvd_backend_t *backend,
                              fn_get_shader_records_t fn_get_shader_records,
                              NSString *mslSource,
                              NSString *kernelName,
                              uint32_t expectedBindingMask,
                              size_t expectedRecordIdx)
{
    NSError *err = nil;
    id<MTLLibrary> lib = [device newLibraryWithSource:mslSource options:nil error:&err];
    CHECK(lib != nil && err == nil, "newLibraryWithSource(%s) failed: %s",
          kernelName.UTF8String,
          err ? err.localizedDescription.UTF8String : "(no error)");

    id<MTLFunction> fn = [lib newFunctionWithName:kernelName];
    CHECK(fn != nil, "newFunctionWithName:@\"%s\" returned nil", kernelName.UTF8String);
    CHECK(fn.functionType == MTLFunctionTypeKernel, "expected MTLFunctionTypeKernel");
    CHECK([fn respondsToSelector:@selector(bitcodeData)],
          "MTLFunction does not respond to -bitcodeData");

    NSData *bc = [(id)fn performSelector:@selector(bitcodeData)];
    CHECK(bc != nil && bc.length >= 20, "expected non-empty AIR bitcodeData");
    uint32_t magic = 0;
    memcpy(&magic, bc.bytes, sizeof(magic));
    CHECK(magic == 0x0B17C0DEU || magic == 0xDEC04342U,
          "unexpected AIR bitcode magic: 0x%08x", magic);

    NSError *psoErr = nil;
    id<MTLComputePipelineState> pso = [device newComputePipelineStateWithFunction:fn error:&psoErr];
    CHECK(pso != nil && psoErr == nil, "pipeline creation for %s failed: %s",
          kernelName.UTF8String,
          psoErr ? psoErr.localizedDescription.UTF8String : "(no error)");
    CHECK(pso.threadExecutionWidth == 32 && pso.maxTotalThreadsPerThreadgroup == 1024,
          "unexpected pipeline metadata for %s", kernelName.UTF8String);

    id<NVDTestPipelineIntrospect> nvdPso = (id<NVDTestPipelineIntrospect>)pso;
    NSData *sass = [nvdPso sassData];
    NSUInteger sassSize = [nvdPso sassSize];
    uint32_t gprs = [nvdPso gprCount];
    uint32_t instrs = [nvdPso instructionCount];
    uint32_t barriers = [nvdPso barrierCount];
    uint32_t bmask = [nvdPso bufferBindingMask];
    uint32_t sm = [nvdPso smVersion];

    printf("  kernel=%s: AIR=%lu B (magic=0x%08x) -> sm_%u SASS=%lu B, %u instrs, %u GPRs, %u barriers, buffers=0x%x\n",
           kernelName.UTF8String,
           (unsigned long)bc.length,
           magic,
           sm,
           (unsigned long)sassSize,
           instrs,
           gprs,
           barriers,
           bmask);

    CHECK(sm == 75, "expected SM 75, got %u", sm);
    CHECK(sass != nil && sass.length == sassSize && sassSize > 0 && (sassSize % 16) == 0,
          "invalid SASS binary for %s (size=%lu)", kernelName.UTF8String, (unsigned long)sassSize);
    CHECK(gprs > 0 && instrs > 0,
          "expected non-zero GPRs (%u) and instructions (%u) for %s",
          gprs, instrs, kernelName.UTF8String);
    CHECK(bmask == expectedBindingMask,
          "bufferBindingMask mismatch for %s: got 0x%x, expected 0x%x",
          kernelName.UTF8String, bmask, expectedBindingMask);

    nvd_mock_shader_record_t sRecs[16];
    size_t nSRecs = fn_get_shader_records(backend, sRecs, 16);
    CHECK(nSRecs > expectedRecordIdx, "expected at least %zu shader records, got %zu",
          expectedRecordIdx + 1, nSRecs);
    const nvd_mock_shader_record_t *r = &sRecs[expectedRecordIdx];
    CHECK(r->ir_kind == NVD_SHADER_IR_AIR &&
              strcmp(r->entry_name, kernelName.UTF8String) == 0 &&
              r->ir_size == bc.length &&
              r->ir_magic == magic &&
              r->valid_header &&
              r->compiled_sass &&
              r->sass_size == sassSize &&
              r->num_gprs == gprs &&
              r->num_instrs == instrs &&
              r->buffer_binding_mask == expectedBindingMask,
          "mock backend shader record mismatch for %s", kernelName.UTF8String);

    return EXIT_SUCCESS;
}

static int
test_msl_to_sass_pipelines(id<MTLDevice, NVDTestDeviceIntrospect> device,
                           nvd_backend_t *backend,
                           fn_get_shader_records_t fn_get_shader_records)
{
    printf("==> [7/9] In-process MSL -> AIR -> NIR -> NAK -> SM 75 SASS compilation\n");

    NSString *vecAddMsl =
        @"#include <metal_stdlib>\n"
        @"using namespace metal;\n"
        @"kernel void vec_add(device const float *a [[buffer(0)]],\n"
        @"                    device const float *b [[buffer(1)]],\n"
        @"                    device float *out [[buffer(2)]],\n"
        @"                    uint gid [[thread_position_in_grid]]) {\n"
        @"    out[gid] = a[gid] + b[gid];\n"
        @"}\n";

    if (compile_and_verify_msl_kernel(device, backend, fn_get_shader_records,
                                      vecAddMsl, @"vec_add", 0x7U, 1) != EXIT_SUCCESS) {
        return EXIT_FAILURE;
    }

    NSString *saxpyMsl =
        @"#include <metal_stdlib>\n"
        @"using namespace metal;\n"
        @"kernel void saxpy(device const float *a [[buffer(0)]],\n"
        @"                  device const float *b [[buffer(1)]],\n"
        @"                  device float *out [[buffer(2)]],\n"
        @"                  constant float &scale [[buffer(3)]],\n"
        @"                  uint gid [[thread_position_in_grid]]) {\n"
        @"    out[gid] = a[gid] * scale + b[gid];\n"
        @"}\n";

    if (compile_and_verify_msl_kernel(device, backend, fn_get_shader_records,
                                      saxpyMsl, @"saxpy", 0xFU, 2) != EXIT_SUCCESS) {
        return EXIT_FAILURE;
    }

    /* Verify clean error reporting when given corrupt AIR bitcode. */
    const uint32_t badAir[6] = { 0x0B17C0DEU, 0, 20, 4, 0xFFFFFFFFU, 0xDEADBEEFU };
    NSData *badAirData = [NSData dataWithBytes:badAir length:sizeof(badAir)];
    id<MTLLibrary> badLib =
        [device newOfflineLibraryWithFunctions:@{ @"bad_kernel" : badAirData }
                                        irKind:NVD_SHADER_IR_AIR];
    id<MTLFunction> badFn = [badLib newFunctionWithName:@"bad_kernel"];
    CHECK(badFn != nil, "expected offline function for bad_kernel");
    NSError *badErr = nil;
    id<MTLComputePipelineState> badPso =
        [device newComputePipelineStateWithFunction:badFn error:&badErr];
    CHECK(badPso == nil && badErr != nil,
          "expected clean failure for corrupt AIR bitcode");
    printf("  corrupt AIR cleanly rejected: %s\n", badErr.localizedDescription.UTF8String);

    /* Verify MSL 3.2 global atomics now compile cleanly to SM 75 SASS. */
    NSString *atomicMsl =
        @"#include <metal_stdlib>\n"
        @"using namespace metal;\n"
        @"kernel void atomic_supported(device atomic_uint *out [[buffer(0)]],\n"
        @"                             uint gid [[thread_position_in_grid]]) {\n"
        @"    atomic_fetch_add_explicit(out, gid, memory_order_relaxed);\n"
        @"}\n";
    NSError *atomicLibErr = nil;
    id<MTLLibrary> atomicLib = [device newLibraryWithSource:atomicMsl options:nil error:&atomicLibErr];
    CHECK(atomicLib != nil && atomicLibErr == nil, "failed to compile atomic_supported to AIR");
    id<MTLFunction> atomicFn = [atomicLib newFunctionWithName:@"atomic_supported"];
    CHECK(atomicFn != nil, "atomic_supported function missing");
    NSError *atomicPsoErr = nil;
    id<MTLComputePipelineState> atomicPso =
        [device newComputePipelineStateWithFunction:atomicFn error:&atomicPsoErr];
    CHECK(atomicPso != nil && atomicPsoErr == nil,
          "expected MSL 3.2 atomic_fetch_add_explicit to compile cleanly");
    printf("  MSL 3.2 atomic_supported compiled cleanly\n");

    /* Verify clean error reporting when real AIR uses an unsupported Apple-only intrinsic. */
    NSString *unsupportedMsl =
        @"#include <metal_stdlib>\n"
        @"#include <metal_simdgroup_matrix>\n"
        @"using namespace metal;\n"
        @"kernel void simdgroup_mm_unsupported(device float *a [[buffer(0)]],\n"
        @"                                     device float *b [[buffer(1)]],\n"
        @"                                     device float *c [[buffer(2)]]) {\n"
        @"    simdgroup_float8x8 ma, mb, mc;\n"
        @"    simdgroup_load(ma, a, 8);\n"
        @"    simdgroup_load(mb, b, 8);\n"
        @"    simdgroup_multiply_accumulate(mc, ma, mb, mc);\n"
        @"    simdgroup_store(mc, c, 8);\n"
        @"}\n";
    NSError *trigLibErr = nil;
    id<MTLLibrary> trigLib = [device newLibraryWithSource:unsupportedMsl options:nil error:&trigLibErr];
    CHECK(trigLib != nil && trigLibErr == nil, "failed to compile simdgroup_mm_unsupported to AIR");
    id<MTLFunction> trigFn = [trigLib newFunctionWithName:@"simdgroup_mm_unsupported"];
    CHECK(trigFn != nil, "simdgroup_mm_unsupported function missing");
    NSError *trigPsoErr = nil;
    id<MTLComputePipelineState> trigPso =
        [device newComputePipelineStateWithFunction:trigFn error:&trigPsoErr];
    CHECK(trigPso == nil && trigPsoErr != nil,
          "expected clean failure for unsupported AIR intrinsic");
    printf("  unsupported AIR intrinsic cleanly rejected: %s\n",
           trigPsoErr.localizedDescription.UTF8String);

    return EXIT_SUCCESS;
}

static int
verify_nil_texture(id<MTLDevice> device,
                   const char *label,
                   MTLPixelFormat fmt,
                   NSUInteger w,
                   NSUInteger h,
                   BOOL mipmapped,
                   uint32_t bpp)
{
    MTLTextureDescriptor *td =
        [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:fmt
                                                           width:w
                                                          height:h
                                                       mipmapped:mipmapped];
    id<MTLTexture> tex = [device newTextureWithDescriptor:td];
    CHECK(tex != nil, "newTextureWithDescriptor(%s) returned nil", label);

    id<NVDTestTextureIntrospect> nvdTex = (id<NVDTestTextureIntrospect>)tex;
    BOOL valid = [nvdTex nilLayoutValid];
    uint64_t sizeB = [nvdTex nilSizeBytes];
    uint32_t alignB = [nvdTex nilAlignBytes];
    uint16_t tileMode = [nvdTex nilTileMode];
    uint32_t gobHeight = [nvdTex nilGobHeight];
    uint8_t gobType = [nvdTex nilGobType];
    uint64_t linearMin = (uint64_t)w * (uint64_t)h * (uint64_t)bpp;

    printf("  tex %-26s (%lux%lu, mips=%lu): size_B=%llu, align_B=%u, tile_mode=0x%03x, gob_type=%u, gob_height=%u\n",
           label,
           (unsigned long)w,
           (unsigned long)h,
           (unsigned long)tex.mipmapLevelCount,
           (unsigned long long)sizeB,
           alignB,
           tileMode,
           gobType,
           gobHeight);

    CHECK(valid, "nil layout not valid for %s", label);
    CHECK(sizeB >= linearMin, "nil size_B (%llu) < linear minimum (%llu) for %s",
          (unsigned long long)sizeB, (unsigned long long)linearMin, label);
    CHECK(alignB >= 4096 && (alignB & (alignB - 1)) == 0,
          "nil align_B (%u) not a >=4KiB power of two for %s", alignB, label);
    CHECK((sizeB % alignB) == 0,
          "nil size_B (%llu) not aligned to align_B (%u) for %s",
          (unsigned long long)sizeB, alignB, label);
    CHECK(gobHeight == 8, "expected Turing GOB height 8, got %u for %s", gobHeight, label);
    CHECK(tex.allocatedSize == sizeB,
          "allocatedSize (%lu) != nilSizeBytes (%llu) for %s",
          (unsigned long)tex.allocatedSize, (unsigned long long)sizeB, label);

    return EXIT_SUCCESS;
}

static int
test_nil_texture_layouts(id<MTLDevice> device)
{
    printf("==> [8/9] Mesa nil Turing (TU106) block-linear texture layout verification\n");

    if (verify_nil_texture(device, "RGBA8Unorm 1920x1080",
                           MTLPixelFormatRGBA8Unorm, 1920, 1080, NO, 4) != EXIT_SUCCESS)
        return EXIT_FAILURE;

    if (verify_nil_texture(device, "RGBA8Unorm 256x256 mip",
                           MTLPixelFormatRGBA8Unorm, 256, 256, YES, 4) != EXIT_SUCCESS)
        return EXIT_FAILURE;

    if (verify_nil_texture(device, "BGRA8Unorm 1280x720",
                           MTLPixelFormatBGRA8Unorm, 1280, 720, NO, 4) != EXIT_SUCCESS)
        return EXIT_FAILURE;

    if (verify_nil_texture(device, "R32Float 512x512",
                           MTLPixelFormatR32Float, 512, 512, NO, 4) != EXIT_SUCCESS)
        return EXIT_FAILURE;

    if (verify_nil_texture(device, "RGBA16Float 512x512",
                           MTLPixelFormatRGBA16Float, 512, 512, NO, 8) != EXIT_SUCCESS)
        return EXIT_FAILURE;

    return EXIT_SUCCESS;
}

static int
test_turing_rmapi_command_stream(void *handle, Class nvdDeviceClass)
{
    printf("==> [9/9] Turing TU106 RMAPI-mock QMD v2.2 & GPFIFO pushbuffer verification\n");

    nvd_backend_t *(*rejectClass)(uint32_t) = dlsym(handle, "nvd_rmapi_backend_create_mock_rejecting_class");
    const char *(*lastError)(void) = dlsym(handle, "nvd_rmapi_backend_last_error");
    CHECK(rejectClass && lastError, "missing initialization diagnostics helpers");
    const struct { uint32_t class_id; const char *name; } missing[] = {
        {0x0041, "root client"}, {0x0080, "device ("}, {0x2080, "subdevice"},
        {0x90f1, "VASpace"}, {0xc461, "usermode"},
    };
    for (size_t i = 0; i < sizeof(missing) / sizeof(missing[0]); i++) {
        nvd_backend_t *rejected = rejectClass(missing[i].class_id);
        CHECK(rejected == NULL && strstr(lastError(), missing[i].name) && strstr(lastError(), "0x00000056"),
              "initialization failure for 0x%x lost its step/status: %s", missing[i].class_id, lastError());
    }

    fn_rmapi_get_stats_t fn_rm_stats =
        (fn_rmapi_get_stats_t)dlsym(handle, "nvd_rmapi_backend_get_stats");
    fn_rmapi_get_submissions_t fn_rm_subs =
        (fn_rmapi_get_submissions_t)dlsym(handle, "nvd_rmapi_backend_get_submissions");
    fn_rmapi_gpu_va_to_cpu_t fn_va_to_cpu =
        (fn_rmapi_gpu_va_to_cpu_t)dlsym(handle, "nvd_rmapi_backend_gpu_va_to_cpu");
    fn_rmapi_shader_gpu_va_t fn_shader_va =
        (fn_rmapi_shader_gpu_va_t)dlsym(handle, "nvd_rmapi_backend_shader_gpu_va");
    fn_pb_hdr_decode_t fn_pb_decode =
        (fn_pb_hdr_decode_t)dlsym(handle, "nvd_pb_hdr_decode");
    fn_gpfifo_decode_t fn_gp_decode =
        (fn_gpfifo_decode_t)dlsym(handle, "nvd_gpfifo_entry_decode");
    fn_qmd_decode_t fn_qmd_decode =
        (fn_qmd_decode_t)dlsym(handle, "nvd_turing_qmd_decode");

    CHECK(fn_rm_stats && fn_rm_subs && fn_va_to_cpu && fn_shader_va &&
              fn_pb_decode && fn_gp_decode && fn_qmd_decode,
          "failed to resolve RMAPI/Turing encoder/decoder symbols");

    id<MTLDevice, NVDTestDeviceIntrospect> rmDevice =
        [(id)nvdDeviceClass newOfflineRmapiDevice];
    CHECK(rmDevice != nil, "newOfflineRmapiDevice returned nil");
    nvd_backend_t *rmBackend = [rmDevice backend];
    CHECK(rmBackend != NULL, "rmDevice.backend is NULL");

    nvd_rmapi_stats_t rstats;
    fn_rm_stats(rmBackend, &rstats);
    CHECK(!rstats.live_mode && rstats.h_client != 0 && rstats.h_device != 0 &&
              rstats.h_subdevice != 0 && rstats.h_vaspace != 0 && rstats.h_usermode != 0,
          "invalid RMAPI object hierarchy handles");
    printf("  device.name = %s (hClient=0x%x, hVaspace=0x%x, hUsermode=0x%x)\n",
           rmDevice.name.UTF8String, rstats.h_client, rstats.h_vaspace, rstats.h_usermode);

    /* Compile real MSL vec_add -> SM 75 SASS uploaded into RM GPU VA. */
    NSString *vecAddMsl =
        @"#include <metal_stdlib>\n"
        @"using namespace metal;\n"
        @"kernel void vec_add(device const float *a [[buffer(0)]],\n"
        @"                    device const float *b [[buffer(1)]],\n"
        @"                    device float *out [[buffer(2)]],\n"
        @"                    uint gid [[thread_position_in_grid]]) {\n"
        @"    out[gid] = a[gid] + b[gid];\n"
        @"}\n";
    NSError *err = nil;
    id<MTLLibrary> lib = [rmDevice newLibraryWithSource:vecAddMsl options:nil error:&err];
    CHECK(lib != nil && err == nil, "RMAPI newLibraryWithSource(vec_add) failed: %s",
          err ? err.localizedDescription.UTF8String : "(no error)");
    id<MTLFunction> fn = [lib newFunctionWithName:@"vec_add"];
    CHECK(fn != nil, "vec_add function missing");
    id<MTLComputePipelineState> pso = [rmDevice newComputePipelineStateWithFunction:fn error:&err];
    CHECK(pso != nil && err == nil, "RMAPI pipeline creation failed: %s",
          err ? err.localizedDescription.UTF8String : "(no error)");

    id<NVDTestPipelineIntrospect> nvdPso = (id<NVDTestPipelineIntrospect>)pso;
    uint64_t shaderGpuVa = fn_shader_va(rmBackend, [nvdPso backendShader]);
    NSData *sassData = [nvdPso sassData];
    CHECK(shaderGpuVa != 0 && (shaderGpuVa & 0xFFULL) == 0,
          "shader GPU VA 0x%llx not 256-byte aligned", (unsigned long long)shaderGpuVa);
    CHECK([nvdPso gprCount] == 24, "expected vec_add GPR count == 24, got %u", [nvdPso gprCount]);
    CHECK(sassData != nil && sassData.length > 0, "expected non-empty vec_add SASS");

    /* Allocate 3 MTLBuffers via librmapi. */
    const size_t kBufBytes = 1024;
    id<MTLBuffer> buf0 = [rmDevice newBufferWithLength:kBufBytes options:MTLResourceStorageModeShared];
    id<MTLBuffer> buf1 = [rmDevice newBufferWithLength:kBufBytes options:MTLResourceStorageModeShared];
    id<MTLBuffer> buf2 = [rmDevice newBufferWithLength:kBufBytes options:MTLResourceStorageModeShared];
    CHECK(buf0 && buf1 && buf2, "failed to allocate 3 RMAPI MTLBuffers");
    CHECK(buf0.gpuAddress != 0 && buf1.gpuAddress != 0 && buf2.gpuAddress != 0 &&
              buf0.gpuAddress != buf1.gpuAddress && buf1.gpuAddress != buf2.gpuAddress,
          "expected distinct non-zero RMAPI GPU VAs");

    uint8_t *p0 = (uint8_t *)buf0.contents;
    for (size_t i = 0; i < kBufBytes; i++)
        p0[i] = (uint8_t)((i * 3 + 7) & 0xFF);

    id<MTLCommandQueue> queue = [rmDevice newCommandQueue];
    CHECK(queue != nil, "RMAPI newCommandQueue returned nil");

    /* Submission 1: Blit copy + Blit fill + Compute dispatch(grid=4x2x1, tg=64x1x1). */
    id<MTLCommandBuffer> cb1 = [queue commandBuffer];
    CHECK(cb1 != nil, "RMAPI commandBuffer 1 returned nil");

    id<MTLBlitCommandEncoder> blit = [cb1 blitCommandEncoder];
    [blit copyFromBuffer:buf0 sourceOffset:64 toBuffer:buf1 destinationOffset:128 size:256];
    [blit fillBuffer:buf2 range:NSMakeRange(0, 64) value:0xCD];
    [blit endEncoding];

    id<MTLComputeCommandEncoder> comp1 = [cb1 computeCommandEncoder];
    [comp1 setComputePipelineState:pso];
    [comp1 setBuffer:buf0 offset:0 atIndex:0];
    [comp1 setBuffer:buf1 offset:0 atIndex:1];
    [comp1 setBuffer:buf2 offset:0 atIndex:2];
    [comp1 setThreadgroupMemoryLength:512 atIndex:0];
    [comp1 dispatchThreadgroups:MTLSizeMake(4, 2, 1)
          threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
    [comp1 endEncoding];

    [cb1 commit];
    [cb1 waitUntilCompleted];
    CHECK(cb1.status == MTLCommandBufferStatusCompleted,
          "RMAPI cb1 did not complete (status=%lu)", (unsigned long)cb1.status);

    /* Verify offline host mirror of blit copy & fill. */
    const uint8_t *p1 = (const uint8_t *)buf1.contents;
    const uint8_t *p2 = (const uint8_t *)buf2.contents;
    CHECK(memcmp(p1 + 128, p0 + 64, 256) == 0, "RMAPI mock blit copy mismatch");
    for (size_t i = 0; i < 64; i++) {
        CHECK(p2[i] == 0xCD, "RMAPI mock blit fill mismatch at byte %zu", i);
    }

    /* Submission 2: Second dispatch to verify monotonically increasing GPFIFO fence. */
    id<MTLCommandBuffer> cb2 = [queue commandBuffer];
    id<MTLComputeCommandEncoder> comp2 = [cb2 computeCommandEncoder];
    [comp2 setComputePipelineState:pso];
    [comp2 setBuffer:buf0 offset:0 atIndex:0];
    [comp2 setBuffer:buf1 offset:0 atIndex:1];
    [comp2 setBuffer:buf2 offset:0 atIndex:2];
    [comp2 dispatchThreadgroups:MTLSizeMake(8, 1, 1)
          threadsPerThreadgroup:MTLSizeMake(32, 1, 1)];
    [comp2 endEncoding];
    [cb2 commit];
    [cb2 waitUntilCompleted];
    CHECK(cb2.status == MTLCommandBufferStatusCompleted, "RMAPI cb2 did not complete");

    /* Inspect & decode raw Turing pushbuffer and QMD from both submissions. */
    nvd_rmapi_submission_record_t subs[4];
    size_t nSubs = fn_rm_subs(rmBackend, subs, 4);
    CHECK(nSubs == 2, "expected 2 RMAPI submissions, got %zu", nSubs);
    CHECK(subs[0].fence_value == 1 && subs[1].fence_value == 2,
          "expected monotonic fences 1, 2; got %llu, %llu",
          (unsigned long long)subs[0].fence_value, (unsigned long long)subs[1].fence_value);

    /* Decode GPFIFO entry for submission 0. */
    uint64_t gpVa = 0;
    uint32_t gpDwords = 0;
    bool gpSync = true;
    fn_gp_decode(subs[0].gp_entry, &gpVa, &gpDwords, &gpSync);
    CHECK(gpVa == subs[0].pb_gpu_va && gpDwords == subs[0].pb_dword_count && !gpSync,
          "GPFIFO entry decode mismatch (va=0x%llx, dw=%u)",
          (unsigned long long)gpVa, gpDwords);

    /* Walk submission 0 pushbuffer dwords and verify NVC5B5, NVC5C0, and NVC56F methods. */
    bool seenCopy = false, seenFill = false, seenInval = false;
    bool seenPcasA = false, seenPcasB = false, seenSem = false;
    uint64_t copySrcVa = 0, copyDstVa = 0;
    uint32_t copyLen = 0, copyLaunch = 0;
    uint32_t fillConstA = 0, fillLaunch = 0;
    uint64_t fillDstVa = 0;
    uint64_t qmdVaFromPb = 0;
    uint32_t pcasBVal = 0;
    uint64_t semVaFromPb = 0, semPayloadFromPb = 0;
    uint32_t semExecFromPb = 0;

    uint32_t curCopyInHi = 0, curCopyInLo = 0, curCopyOutHi = 0, curCopyOutLo = 0;
    uint32_t curCopyLen = 0, curRemapA = 0;
    uint32_t curSemLo = 0, curSemHi = 0, curSemPayLo = 0, curSemPayHi = 0;

    size_t idx = 0;
    while (idx < subs[0].pb_dword_count) {
        nvd_pb_hdr_decoded_t h = fn_pb_decode(subs[0].pb_dwords[idx++]);
        if (h.op == NVD_PB_OP_IMMD) {
            if (h.subch == NVD_SUBCH_COPY && h.method == NVD_MTHD_C5B5_LAUNCH_DMA) {
                uint32_t launch = h.count_or_imm;
                if (launch & (1U << 10)) { /* REMAP_ENABLE -> fillBuffer */
                    seenFill = true;
                    fillConstA = curRemapA;
                    fillDstVa = ((uint64_t)curCopyOutHi << 32) | curCopyOutLo;
                    fillLaunch = launch;
                } else {
                    seenCopy = true;
                    copySrcVa = ((uint64_t)curCopyInHi << 32) | curCopyInLo;
                    copyDstVa = ((uint64_t)curCopyOutHi << 32) | curCopyOutLo;
                    copyLen = curCopyLen;
                    copyLaunch = launch;
                }
            } else if (h.subch == NVD_SUBCH_COMPUTE &&
                       h.method == NVD_MTHD_C5C0_INVALIDATE_SHADER_CACHES) {
                seenInval = (h.count_or_imm == 0x1011U);
            } else if (h.subch == NVD_SUBCH_COMPUTE &&
                       h.method == NVD_MTHD_C5C0_SEND_SIGNALING_PCAS_B) {
                seenPcasB = true;
                pcasBVal = h.count_or_imm;
            }
            continue;
        }

        CHECK(h.op == NVD_PB_OP_INC || h.op == NVD_PB_OP_NON_INC || h.op == NVD_PB_OP_ONE_INC,
              "unexpected pushbuf opcode %u at dw %zu", h.op, idx - 1);
        CHECK(idx + h.count_or_imm <= subs[0].pb_dword_count,
              "truncated pushbuf method payload at dw %zu", idx - 1);

        for (uint32_t k = 0; k < h.count_or_imm; k++) {
            uint32_t m = h.method;
            if (h.op == NVD_PB_OP_INC)
                m += k * 4U;
            else if (h.op == NVD_PB_OP_ONE_INC && k > 0)
                m += 4U;
            uint32_t val = subs[0].pb_dwords[idx++];

            if (h.subch == NVD_SUBCH_COPY) {
                if (m == NVD_MTHD_C5B5_OFFSET_IN_UPPER) curCopyInHi = val;
                else if (m == NVD_MTHD_C5B5_OFFSET_IN_LOWER) curCopyInLo = val;
                else if (m == NVD_MTHD_C5B5_OFFSET_OUT_UPPER) curCopyOutHi = val;
                else if (m == NVD_MTHD_C5B5_OFFSET_OUT_LOWER) curCopyOutLo = val;
                else if (m == NVD_MTHD_C5B5_LINE_LENGTH_IN) curCopyLen = val;
                else if (m == NVD_MTHD_C5B5_SET_REMAP_CONST_A) curRemapA = val;
            } else if (h.subch == NVD_SUBCH_COMPUTE) {
                if (m == NVD_MTHD_C5C0_SEND_PCAS_A) {
                    seenPcasA = true;
                    qmdVaFromPb = (uint64_t)val << 8;
                }
            } else if (h.subch == NVD_SUBCH_HOST) {
                if (m == NVD_MTHD_C56F_SEM_ADDR_LO) curSemLo = val;
                else if (m == NVD_MTHD_C56F_SEM_ADDR_HI) curSemHi = val;
                else if (m == NVD_MTHD_C56F_SEM_PAYLOAD_LO) curSemPayLo = val;
                else if (m == NVD_MTHD_C56F_SEM_PAYLOAD_HI) curSemPayHi = val;
                else if (m == NVD_MTHD_C56F_SEM_EXECUTE) {
                    seenSem = true;
                    semVaFromPb = ((uint64_t)curSemHi << 32) | curSemLo;
                    semPayloadFromPb = ((uint64_t)curSemPayHi << 32) | curSemPayLo;
                    semExecFromPb = val;
                }
            }
        }
    }

    CHECK(seenCopy, "pushbuffer missing NVC5B5 copy LAUNCH_DMA");
    CHECK(copySrcVa == buf0.gpuAddress + 64 &&
              copyDstVa == buf1.gpuAddress + 128 &&
              copyLen == 256,
          "NVC5B5 copy mismatch: src=0x%llx dst=0x%llx len=%u",
          (unsigned long long)copySrcVa, (unsigned long long)copyDstVa, copyLen);
    CHECK(seenFill && fillConstA == 0xCDCDCDCDU && fillDstVa == buf2.gpuAddress,
          "NVC5B5 fill mismatch: const=0x%08x dst=0x%llx",
          fillConstA, (unsigned long long)fillDstVa);
    CHECK(seenInval, "pushbuffer missing NVC5C0 INVALIDATE_SHADER_CACHES");
    CHECK(seenPcasA && qmdVaFromPb != 0 && (qmdVaFromPb & 0xFFULL) == 0,
          "pushbuffer missing aligned NVC5C0 SEND_PCAS_A (va=0x%llx)",
          (unsigned long long)qmdVaFromPb);
    CHECK(seenPcasB && pcasBVal == 0x3U,
          "pushbuffer missing NVC5C0 SEND_SIGNALING_PCAS_B == 0x3 (got 0x%x)", pcasBVal);
    CHECK(seenSem && semVaFromPb == subs[0].sem_gpu_va && semPayloadFromPb == 1ULL &&
              (semExecFromPb & 0x7U) == 1U && (semExecFromPb & (1U << 20)) != 0 &&
              (semExecFromPb & (1U << 24)) != 0,
          "NVC56F semaphore release mismatch (va=0x%llx pay=%llu exec=0x%08x)",
          (unsigned long long)semVaFromPb, (unsigned long long)semPayloadFromPb, semExecFromPb);

    /* Pointer-chase QMD directly from GPU-mapped ring via qmdVaFromPb and decode it. */
    const nvd_turing_qmd_t *liveQmd =
        (const nvd_turing_qmd_t *)fn_va_to_cpu(rmBackend, qmdVaFromPb, sizeof(nvd_turing_qmd_t));
    CHECK(liveQmd != NULL, "failed to resolve QMD VA 0x%llx in GPU ring",
          (unsigned long long)qmdVaFromPb);

    nvd_turing_qmd_decoded_t qd;
    fn_qmd_decode(liveQmd, &qd);
    CHECK(qd.qmd_major_version == 2 && qd.qmd_version == 2,
          "expected QMD v2.2, got v%u.%u", qd.qmd_major_version, qd.qmd_version);
    CHECK(qd.program_va == shaderGpuVa,
          "QMD program_va mismatch: 0x%llx vs 0x%llx",
          (unsigned long long)qd.program_va, (unsigned long long)shaderGpuVa);

    /* Verify uploaded SM 75 SASS bytes at QMD program_va match compiled SASS. */
    const void *gpuCode = fn_va_to_cpu(rmBackend, qd.program_va, sassData.length);
    CHECK(gpuCode != NULL && memcmp(gpuCode, sassData.bytes, sassData.length) == 0,
          "GPU code bytes at QMD program_va do not match compiled SM 75 SASS");

    CHECK(qd.cb0_valid && qd.cb0_invalidate && (qd.cb0_va & 0xFFULL) == 0 && qd.cb0_size == 256,
          "QMD CB0 descriptor mismatch (valid=%d va=0x%llx size=%u)",
          qd.cb0_valid, (unsigned long long)qd.cb0_va, qd.cb0_size);

    /* Pointer-chase CB0 directly from GPU-mapped ring and verify [buf0, buf1, buf2] VAs. */
    const uint64_t *cb0 = (const uint64_t *)fn_va_to_cpu(rmBackend, qd.cb0_va, qd.cb0_size);
    CHECK(cb0 != NULL, "failed to resolve CB0 VA 0x%llx in GPU ring",
          (unsigned long long)qd.cb0_va);
    CHECK(cb0[0] == buf0.gpuAddress && cb0[1] == buf1.gpuAddress && cb0[2] == buf2.gpuAddress,
          "CB0 buffer VA table mismatch: [0x%llx, 0x%llx, 0x%llx] vs [0x%llx, 0x%llx, 0x%llx]",
          (unsigned long long)cb0[0], (unsigned long long)cb0[1], (unsigned long long)cb0[2],
          (unsigned long long)buf0.gpuAddress, (unsigned long long)buf1.gpuAddress,
          (unsigned long long)buf2.gpuAddress);

    CHECK(qd.grid_dim[0] == 4 && qd.grid_dim[1] == 2 && qd.grid_dim[2] == 1,
          "QMD grid_dim mismatch: %ux%ux%u", qd.grid_dim[0], qd.grid_dim[1], qd.grid_dim[2]);
    CHECK(qd.block_dim[0] == 64 && qd.block_dim[1] == 1 && qd.block_dim[2] == 1,
          "QMD block_dim mismatch: %ux%ux%u", qd.block_dim[0], qd.block_dim[1], qd.block_dim[2]);
    CHECK(qd.register_count == 24, "expected QMD register_count == 24, got %u", qd.register_count);
    CHECK(qd.shared_mem_bytes == 512 && qd.min_sm_smem_cfg == 9 && qd.max_sm_smem_cfg == 17,
          "QMD shared_mem mismatch: bytes=%u min=%u max=%u",
          qd.shared_mem_bytes, qd.min_sm_smem_cfg, qd.max_sm_smem_cfg);
    CHECK(qd.barrier_count == 0, "expected barrier_count == 0, got %u", qd.barrier_count);
    CHECK(qd.release0_enable && qd.release0_one_word && qd.release_membar_sys &&
              qd.release0_va == subs[0].qmd_sem_gpu_va && qd.release0_payload == 1U,
          "QMD release0 semaphore mismatch (en=%d va=0x%llx pay=%u)",
          qd.release0_enable, (unsigned long long)qd.release0_va, qd.release0_payload);

    /* Verify submission 1 fence value in its pushbuffer semaphore release & QMD payload == 2. */
    bool seenSem2 = false;
    uint64_t semPay2 = 0, qmdVa2 = 0;
    size_t idx2 = 0;
    uint32_t pay2Lo = 0, pay2Hi = 0;
    while (idx2 < subs[1].pb_dword_count) {
        nvd_pb_hdr_decoded_t h = fn_pb_decode(subs[1].pb_dwords[idx2++]);
        if (h.op == NVD_PB_OP_IMMD)
            continue;
        for (uint32_t k = 0; k < h.count_or_imm; k++) {
            uint32_t m = h.method + (h.op == NVD_PB_OP_INC ? k * 4U : 0U);
            uint32_t val = subs[1].pb_dwords[idx2++];
            if (h.subch == NVD_SUBCH_COMPUTE && m == NVD_MTHD_C5C0_SEND_PCAS_A)
                qmdVa2 = (uint64_t)val << 8;
            else if (h.subch == NVD_SUBCH_HOST && m == NVD_MTHD_C56F_SEM_PAYLOAD_LO)
                pay2Lo = val;
            else if (h.subch == NVD_SUBCH_HOST && m == NVD_MTHD_C56F_SEM_PAYLOAD_HI)
                pay2Hi = val;
            else if (h.subch == NVD_SUBCH_HOST && m == NVD_MTHD_C56F_SEM_EXECUTE) {
                seenSem2 = true;
                semPay2 = ((uint64_t)pay2Hi << 32) | pay2Lo;
            }
        }
    }
    const nvd_turing_qmd_t *liveQmd2 =
        (const nvd_turing_qmd_t *)fn_va_to_cpu(rmBackend, qmdVa2, sizeof(nvd_turing_qmd_t));
    CHECK(seenSem2 && semPay2 == 2ULL && liveQmd2 != NULL,
          "submission 2 semaphore/QMD mismatch (seen=%d pay=%llu)",
          seenSem2, (unsigned long long)semPay2);
    nvd_turing_qmd_decoded_t qd2;
    fn_qmd_decode(liveQmd2, &qd2);
    CHECK(qd2.grid_dim[0] == 8 && qd2.block_dim[0] == 32 && qd2.release0_payload == 2U,
          "submission 2 QMD mismatch (grid=%u block=%u pay=%u)",
          qd2.grid_dim[0], qd2.block_dim[0], qd2.release0_payload);

    fn_rmapi_fail_control_t failControl = (fn_rmapi_fail_control_t)dlsym(handle, "nvd_rmapi_backend_mock_fail_next_control");
    fn_rmapi_stall_t stall = (fn_rmapi_stall_t)dlsym(handle, "nvd_rmapi_backend_mock_stall_next_submission");
    CHECK(failControl && stall, "missing mock failure controls");
    fn_rm_stats(rmBackend, &rstats);
    CHECK(rstats.schedule_controls == 1 && rstats.token_controls == 1 &&
          rstats.doorbell_writes == 3 && rstats.last_work_submit_token == 0x005a0001,
          "queue must use the mock RM token, not CID, for init and every submit");
    CHECK(rstats.completed_submissions == 2 && rstats.completion_timeouts == 0,
          "successful submission accounting mismatch");

    /* Committing the same Metal command buffer twice must not submit twice. */
    [cb2 commit];
    fn_rm_stats(rmBackend, &rstats);
    CHECK(rstats.submissions == 2, "duplicate commit resubmitted GPU commands");

    /* Inject before the first logical queue on a separate device. A failed
     * schedule/token handshake must publish neither a channel nor a doorbell. */
    id<MTLDevice, NVDTestDeviceIntrospect> other = [(id)nvdDeviceClass newOfflineRmapiDevice];
    CHECK(other && other.backend != rmBackend, "expected a separate mock device");
    for (unsigned fault = 0; fault < 2; fault++) {
        CHECK(failControl(other.backend, fault == 0 ? 0xa06c0101U : 0xc36f0108U, 0x56),
              "failed to inject queue setup failure");
        id<MTLCommandQueue> rejected = [other newCommandQueue];
        CHECK(rejected == nil, "queue setup ignored RM control failure");
        fn_rm_stats(other.backend, &rstats);
        CHECK(rstats.queues_created == 0 && rstats.doorbell_writes == 0,
              "failed queue setup published a doorbell");
    }
    // Race the first successful acquisition. Each worker owns a different
    // Metal queue, but only one channel initialization may reach the backend.
    dispatch_apply(8, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^(size_t i) {
        (void)i;
        @autoreleasepool {
            id<MTLCommandQueue> logical = [other newCommandQueue];
            [[logical commandBuffer] commit];
        }
    });
    fn_rm_stats(other.backend, &rstats);
    CHECK(rstats.queues_created == 1 && rstats.completed_submissions == 8,
          "concurrent first use lost work or created duplicate channels");
    MTLCommandQueueDescriptor *queueDesc = [MTLCommandQueueDescriptor new];
    queueDesc.maxCommandBufferCount = 3;
    for (unsigned i = 0; i < 32; ++i) {
        __weak id retired;
        @autoreleasepool {
            id<MTLCommandQueue> logical = i % 3 == 0 ? [other newCommandQueue] :
                i % 3 == 1 ? [other newCommandQueueWithDescriptor:queueDesc] :
                             [other newCommandQueueWithMaxCommandBufferCount:2];
            retired = logical;
            id<MTLCommandBuffer> cmd = [logical commandBuffer];
            [cmd commit];
            CHECK(cmd && cmd.commandQueue == logical && cmd.status == MTLCommandBufferStatusCompleted,
                  "logical queue %u failed", i);
        }
        CHECK(!retired, "device retained logical queue %u", i);
    }
    fn_rm_stats(other.backend, &rstats);
    CHECK(rstats.queues_created == 1 && rstats.doorbell_writes == 41 &&
          rstats.last_fence == 40 && rstats.completed_submissions == 40,
          "logical queues did not reuse one device channel");
    printf("  PASS: 8 concurrent and 32 sequential queues, three constructors, one channel after setup retries\n");

    /* An overflowing range in the second command rejects the whole batch. */
    const uint8_t before = ((uint8_t *)buf2.contents)[0];
    id<MTLCommandBuffer> invalid = [queue commandBuffer];
    id<MTLBlitCommandEncoder> badBlit = [invalid blitCommandEncoder];
    [badBlit fillBuffer:buf2 range:NSMakeRange(0, 8) value:0x42];
    [badBlit copyFromBuffer:buf0 sourceOffset:NSUIntegerMax toBuffer:buf2 destinationOffset:0 size:8];
    [badBlit endEncoding];
    [invalid commit];
    CHECK(invalid.status == MTLCommandBufferStatusError && invalid.error != nil,
          "invalid range did not fail the Metal command buffer");
    CHECK(((uint8_t *)buf2.contents)[0] == before, "invalid batch partially changed a buffer");
    fn_rm_stats(rmBackend, &rstats);
    CHECK(rstats.submissions == 2 && rstats.doorbell_writes == 3,
          "invalid batch changed published queue state");

    for (unsigned fault = 0; fault < 5; fault++) {
        id<MTLCommandBuffer> badCompute = [queue commandBuffer];
        id<MTLComputeCommandEncoder> bad = [badCompute computeCommandEncoder];
        [bad setComputePipelineState:pso];
        [bad setBuffer:buf0 offset:0 atIndex:0];
        [bad setBuffer:buf1 offset:0 atIndex:1];
        if (fault != 0)
            [bad setBuffer:buf2 offset:fault == 1 ? kBufBytes : 0 atIndex:2];
        if (fault == 2)
            [bad setThreadgroupMemoryLength:UINT32_MAX atIndex:0];
        if (fault == 4)
            [bad dispatchThreads:MTLSizeMake(257, 1, 1) threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
        else
            [bad dispatchThreadgroups:MTLSizeMake(1, 1, 1)
               threadsPerThreadgroup:MTLSizeMake(fault == 3 ? 65536 : 64, 1, 1)];
        [bad endEncoding];
        [badCompute commit];
        CHECK(badCompute.status == MTLCommandBufferStatusError, "invalid compute request %u was submitted", fault);
        fn_rm_stats(rmBackend, &rstats);
        CHECK(rstats.submissions == 2 && rstats.doorbell_writes == 3,
              "invalid compute request %u changed published queue state", fault);
    }

    /* Force GPFIFO, pushbuffer, QMD and CB0 rings to wrap after completed work. */
    for (unsigned i = 0; i < 1100; i++) {
        @autoreleasepool {
            id<MTLCommandBuffer> wrapped = [queue commandBuffer];
            id<MTLComputeCommandEncoder> encoder = [wrapped computeCommandEncoder];
            [encoder setComputePipelineState:pso];
            [encoder setBuffer:buf0 offset:0 atIndex:0];
            [encoder setBuffer:buf1 offset:0 atIndex:1];
            [encoder setBuffer:buf2 offset:0 atIndex:2];
            [encoder dispatchThreadgroups:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(32, 1, 1)];
            [encoder endEncoding];
            [wrapped commit];
            CHECK(wrapped.status == MTLCommandBufferStatusCompleted, "ring wrap failed at %u", i);
        }
    }
    fn_rm_stats(rmBackend, &rstats);
    CHECK(rstats.submissions == 1102 && rstats.completed_submissions == 1102 && rstats.last_fence == 1102,
          "ring wrap lost completion accounting");

    /* Run the real bounded fence wait against a mock that never completes. */
    id<MTLCommandQueue> stalePeer = [rmDevice newCommandQueue];
    CHECK(stalePeer && stalePeer != queue, "missing peer for timeout regression");
    CHECK(stall(rmBackend), "failed to inject a stalled GPU submission");
    __block unsigned completed = 0;
    id<MTLCommandBuffer> timedOut = [queue commandBuffer];
    [timedOut addCompletedHandler:^(id<MTLCommandBuffer> buffer) {
        if (buffer.status == MTLCommandBufferStatusError)
            completed++;
    }];
    [timedOut commit];
    [timedOut waitUntilCompleted];
    CHECK(timedOut.status == MTLCommandBufferStatusError && completed == 1 &&
          [timedOut.error.domain isEqualToString:MTLCommandBufferErrorDomain] &&
          timedOut.error.code == MTLCommandBufferErrorTimeout,
          "stalled GPU did not report a Metal timeout");
    fn_rm_stats(rmBackend, &rstats);
    const uint64_t doorbells = rstats.doorbell_writes;
    CHECK(rstats.completion_timeouts == 1 && rstats.last_fence == 1102 && rstats.completed_submissions == 1102,
          "timeout was counted as a successful completion");
    id<MTLCommandBuffer> afterTimeout = [queue commandBuffer];
    [afterTimeout commit];
    CHECK(afterTimeout.status == MTLCommandBufferStatusError, "failed queue accepted new work");
    fn_rm_stats(rmBackend, &rstats);
    CHECK(rstats.doorbell_writes == doorbells, "failed queue rang a new doorbell");
    id<MTLCommandQueue> replacement = [rmDevice newCommandQueue];
    CHECK(replacement, "failed to replace a retired channel");
    id<MTLCommandBuffer> stale = [stalePeer commandBuffer];
    [stale commit];
    CHECK(stale.status == MTLCommandBufferStatusError, "old peer submitted to a replacement channel");
    id<MTLCommandQueue> freshPeer = [rmDevice newCommandQueue];
    CHECK(freshPeer, "replacement channel unavailable after stale submission");
    for (id<MTLCommandQueue> fresh in @[replacement, freshPeer]) {
        id<MTLCommandBuffer> work = [fresh commandBuffer];
        [work commit];
        CHECK(work.status == MTLCommandBufferStatusCompleted, "replacement queue failed");
    }
    fn_rm_stats(rmBackend, &rstats);
    CHECK(rstats.queues_created == 2 && rstats.doorbell_writes == doorbells + 3 &&
          rstats.last_fence == 2, "stale peer disturbed the replacement channel");
    printf("  PASS: timeout retires shared channel, stale queues cannot evict replacement\n");
    printf("  queue regressions: token failures, rejected ranges, 1100 submissions across ring wrap, timeout and stopped queue passed\n");

    printf("  sub0 pushbuf: %zu dwords @ GPU VA 0x%llx (gp_entry=0x%016llx)\n",
           subs[0].pb_dword_count, (unsigned long long)subs[0].pb_gpu_va,
           (unsigned long long)subs[0].gp_entry);
    printf("    NVC5B5 copy: src=0x%llx -> dst=0x%llx, len=%u B, launch=0x%03x\n",
           (unsigned long long)copySrcVa, (unsigned long long)copyDstVa, copyLen, copyLaunch);
    printf("    NVC5B5 fill: dst=0x%llx, const=0x%08x, launch=0x%03x\n",
           (unsigned long long)fillDstVa, fillConstA, fillLaunch);
    printf("    NVC5C0 disp: INVAL=0x1011, SEND_PCAS_A->QMD=0x%llx, SEND_SIGNALING_PCAS_B=0x%x\n",
           (unsigned long long)qmdVaFromPb, pcasBVal);
    printf("    NVC56F sem : va=0x%llx, payload=%llu (sub1=%llu), exec=0x%08x\n",
           (unsigned long long)semVaFromPb, (unsigned long long)semPayloadFromPb,
           (unsigned long long)semPay2, semExecFromPb);
    printf("  decoded QMD v%u.%u @ 0x%llx:\n",
           qd.qmd_major_version, qd.qmd_version, (unsigned long long)qmdVaFromPb);
    printf("    program_va=0x%llx (verified %lu B SM75 SASS), gprs=%u, smem=%u B (cfg min=%u/tgt=%u/max=%u), barriers=%u\n",
           (unsigned long long)qd.program_va, (unsigned long)sassData.length,
           qd.register_count, qd.shared_mem_bytes,
           qd.min_sm_smem_cfg, qd.target_sm_smem_cfg, qd.max_sm_smem_cfg, qd.barrier_count);
    printf("    grid=%ux%ux%u, block=%ux%ux%u, release0(va=0x%llx, payload=%u)\n",
           qd.grid_dim[0], qd.grid_dim[1], qd.grid_dim[2],
           qd.block_dim[0], qd.block_dim[1], qd.block_dim[2],
           (unsigned long long)qd.release0_va, qd.release0_payload);
    printf("    cb0(valid=%d, va=0x%llx, size=%u B) = [0x%llx, 0x%llx, 0x%llx]\n",
           qd.cb0_valid, (unsigned long long)qd.cb0_va, qd.cb0_size,
           (unsigned long long)cb0[0], (unsigned long long)cb0[1], (unsigned long long)cb0[2]);

    return EXIT_SUCCESS;
}

int
main(int argc, char **argv)
{
    @autoreleasepool {
        if (argc < 2) {
            fprintf(stderr, "Usage: %s /path/to/NVDMetal.bundle/Contents/MacOS/NVDMetal\n",
                    argv[0]);
            return EXIT_FAILURE;
        }

        const char *bundlePath = argv[1];

        printf("==> [1/9] dlopen %s\n", bundlePath);
        void *handle = dlopen(bundlePath, RTLD_NOW | RTLD_LOCAL);
        CHECK(handle != NULL, "dlopen failed: %s", dlerror());

        fn_get_stats_t fn_get_stats = (fn_get_stats_t)dlsym(handle, "nvd_mock_backend_get_stats");
        fn_get_records_t fn_get_records = (fn_get_records_t)dlsym(handle, "nvd_mock_backend_get_records");
        fn_get_shader_records_t fn_get_shader_records =
            (fn_get_shader_records_t)dlsym(handle, "nvd_mock_backend_get_shader_records");
        CHECK(fn_get_stats && fn_get_records && fn_get_shader_records,
              "failed to resolve mock backend inspection symbols");

        printf("==> [2/9] Verify Metal.framework _MTLDevice subclass invariant\n");
        Class mtlBaseClass = NSClassFromString(@"_MTLDevice");
        Class nvdDeviceClass = NSClassFromString(@"NVDMTLDevice");
        CHECK(mtlBaseClass != Nil, "_MTLDevice class not found in Metal.framework");
        CHECK(nvdDeviceClass != Nil, "NVDMTLDevice class not found after dlopen");
        CHECK([nvdDeviceClass isSubclassOfClass:mtlBaseClass],
              "NVDMTLDevice is NOT a subclass of _MTLDevice");
        CHECK([nvdDeviceClass conformsToProtocol:@protocol(MTLDevice)],
              "NVDMTLDevice does not conform to @protocol(MTLDevice)");

        /* Regression (WindowServer crash loop, 2026-12-09): a failed live init
         * must return nil without crashing in -[_MTLDevice dealloc]. NVDCore is
         * not loaded here (and the test sandbox denies iokit-open), so the live
         * backend cannot be created. The port value is only stored on success. */
        printf("  regression: live init without NVDCore must return nil, not crash\n");
        @autoreleasepool {
            id liveDevice = [[nvdDeviceClass alloc]
                initWithAcceleratorPort:(io_service_t)mach_task_self()];
            CHECK(liveDevice == nil, "live init unexpectedly succeeded without NVDCore");
        }

        printf("==> [3/9] Instantiate NVDMTLDevice in offline mock mode (port=IO_OBJECT_NULL)\n");
        id<MTLDevice, NVDTestDeviceIntrospect> device =
            [[nvdDeviceClass alloc] initWithAcceleratorPort:IO_OBJECT_NULL];
        CHECK(device != nil, "initWithAcceleratorPort:IO_OBJECT_NULL returned nil");
        CHECK(test_device_wrapper(device) == EXIT_SUCCESS, "device wrapper regression");
        // Regression: WindowServer's compositor queries the IOAccel-specific
        // capability even though it is absent from the _MTLDevice superclass.
        // Geekbench 7 queried this public selector before submitting any work.
        CHECK([device respondsToSelector:@selector(maxTransferRate)] && device.maxTransferRate == 0,
              "missing maxTransferRate or nonzero mock rate");
        CHECK(nvd_pcie_max_rate(4537603, 7551235, 4353) == 15753846153ULL &&
              nvd_pcie_max_rate(0x103, 0x102, 0x81) == 4000000000ULL &&
              nvd_pcie_max_rate(0x103, 0, 0x83) == 7876923076ULL &&
              !nvd_pcie_max_rate(0, 0, 0) && !nvd_pcie_max_rate(0x10f, 0, 0),
              "PCIe maxTransferRate calculation failed");
        printf("  maxTransferRate: public selector, Gen3 x16, bridge and width limits passed\n");
        Method priorityBand = class_getInstanceMethod(nvdDeviceClass, @selector(supportPriorityBand));
        Method systemPriorityBand = class_getInstanceMethod(NSClassFromString(@"MTLIOAccelDevice"),
                                                            @selector(supportPriorityBand));
        CHECK(priorityBand && systemPriorityBand, "missing compositor supportPriorityBand SPI");
        CHECK(strcmp(method_getTypeEncoding(priorityBand), method_getTypeEncoding(systemPriorityBand)) == 0,
              "supportPriorityBand ABI differs from Metal.framework");
        CHECK(!device.supportPriorityBand, "fixed-priority backend advertised priority bands");
        CHECK(device.maxTextureWidth2D == 16384 && device.maxTextureHeight2D == 16384,
              "compositor 2D texture limits differ from supported resource extents");
        printf("  compositor regression: supportPriorityBand ABI matches Metal.framework and returns NO\n");
        printf("  device.name = %s\n", device.name.UTF8String);
        printf("  maxThreadsPerThreadgroup = %lux%lux%lu, maxThreadgroupMemoryLength = %lu\n",
               (unsigned long)device.maxThreadsPerThreadgroup.width,
               (unsigned long)device.maxThreadsPerThreadgroup.height,
               (unsigned long)device.maxThreadsPerThreadgroup.depth,
               (unsigned long)device.maxThreadgroupMemoryLength);

        nvd_backend_t *backend = [device backend];
        CHECK(backend != NULL, "device.backend is NULL");

        printf("==> [4/9] Allocate buffers, texture, and offline compute pipeline\n");
        id<MTLCommandQueue> queue = [device newCommandQueue];
        CHECK(queue != nil, "newCommandQueue returned nil");

        const size_t kBufSize = 256;
        id<MTLBuffer> srcBuf = [device newBufferWithLength:kBufSize
                                                   options:MTLResourceStorageModeShared];
        id<MTLBuffer> dstBuf = [device newBufferWithLength:kBufSize
                                                   options:MTLResourceStorageModeShared];
        CHECK(srcBuf != nil && dstBuf != nil, "buffer allocation failed");
        CHECK(srcBuf.length == kBufSize && dstBuf.length == kBufSize, "unexpected buffer length");
        CHECK(srcBuf.gpuAddress != 0 && dstBuf.gpuAddress != 0 &&
                  srcBuf.gpuAddress != dstBuf.gpuAddress,
              "invalid synthetic GPU VAs");

        uint8_t *srcBytes = (uint8_t *)srcBuf.contents;
        for (size_t i = 0; i < kBufSize; i++)
            srcBytes[i] = (uint8_t)(i ^ 0xA5);

        /* Texture round-trip check. */
        MTLTextureDescriptor *td =
            [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
                                                               width:4
                                                              height:4
                                                           mipmapped:NO];
        id<MTLTexture> tex = [device newTextureWithDescriptor:td];
        CHECK(tex != nil, "newTextureWithDescriptor returned nil");
        uint32_t pixelsIn[16], pixelsOut[16];
        for (int i = 0; i < 16; i++)
            pixelsIn[i] = 0xFF000000U | (uint32_t)(i * 0x010203U);
        [tex replaceRegion:MTLRegionMake2D(0, 0, 4, 4)
               mipmapLevel:0
                 withBytes:pixelsIn
               bytesPerRow:4 * sizeof(uint32_t)];
        memset(pixelsOut, 0, sizeof(pixelsOut));
        [tex getBytes:pixelsOut
          bytesPerRow:4 * sizeof(uint32_t)
           fromRegion:MTLRegionMake2D(0, 0, 4, 4)
          mipmapLevel:0];
        CHECK(memcmp(pixelsIn, pixelsOut, sizeof(pixelsIn)) == 0, "texture upload/download mismatch");

        /* Offline stub compute pipeline. */
        const uint32_t fakeSpirvMagic = 0x07230203U;
        NSData *stubIr = [NSData dataWithBytes:&fakeSpirvMagic length:sizeof(fakeSpirvMagic)];
        id<MTLLibrary> offlineLib =
            [device newOfflineLibraryWithFunctions:@{ @"nvd_test_kernel" : stubIr }
                                            irKind:NVD_SHADER_IR_SPIRV];
        CHECK(offlineLib != nil, "newOfflineLibraryWithFunctions returned nil");
        id<MTLFunction> fn = [offlineLib newFunctionWithName:@"nvd_test_kernel"];
        CHECK(fn != nil, "newFunctionWithName returned nil");

        NSError *psoErr = nil;
        id<MTLComputePipelineState> pso = [device newComputePipelineStateWithFunction:fn error:&psoErr];
        CHECK(pso != nil && psoErr == nil, "newComputePipelineStateWithFunction failed: %s",
              psoErr ? psoErr.localizedDescription.UTF8String : "unknown");
        CHECK(pso.threadExecutionWidth == 32, "expected Turing warp size 32, got %lu",
              (unsigned long)pso.threadExecutionWidth);
        CHECK(pso.maxTotalThreadsPerThreadgroup == 1024, "expected maxThreads 1024");

        printf("==> [5/9] Encode blit copy + blit fill + compute dispatch and commit\n");
        id<MTLCommandBuffer> cmdBuf = [queue commandBuffer];
        CHECK(cmdBuf != nil, "commandBuffer returned nil");

        __block BOOL scheduledCalled = NO;
        __block BOOL completedCalled = NO;
        [cmdBuf addScheduledHandler:^(id<MTLCommandBuffer> cb) {
            (void)cb;
            scheduledCalled = YES;
        }];
        [cmdBuf addCompletedHandler:^(id<MTLCommandBuffer> cb) {
            (void)cb;
            completedCalled = YES;
        }];

        id<MTLBlitCommandEncoder> blit = [cmdBuf blitCommandEncoder];
        CHECK(blit != nil, "blitCommandEncoder returned nil");
        [blit copyFromBuffer:srcBuf sourceOffset:16 toBuffer:dstBuf destinationOffset:32 size:128];
        [blit fillBuffer:dstBuf range:NSMakeRange(0, 16) value:0x5A];
        [blit endEncoding];

        id<MTLComputeCommandEncoder> comp = [cmdBuf computeCommandEncoder];
        CHECK(comp != nil, "computeCommandEncoder returned nil");
        [comp setComputePipelineState:pso];
        [comp setBuffer:srcBuf offset:0 atIndex:0];
        [comp setBuffer:dstBuf offset:32 atIndex:1];
        [comp setTexture:tex atIndex:0];
        [comp setThreadgroupMemoryLength:256 atIndex:0];
        [comp dispatchThreadgroups:MTLSizeMake(4, 2, 1)
             threadsPerThreadgroup:MTLSizeMake(32, 1, 1)];
        [comp endEncoding];

        [cmdBuf commit];
        [cmdBuf waitUntilCompleted];

        CHECK(cmdBuf.status == MTLCommandBufferStatusCompleted,
              "expected MTLCommandBufferStatusCompleted, got %lu", (unsigned long)cmdBuf.status);
        CHECK(scheduledCalled && completedCalled, "scheduled/completed handlers not invoked");

        /* Verify host-side blit results in dstBuf. */
        const uint8_t *dstBytes = (const uint8_t *)dstBuf.contents;
        for (size_t i = 0; i < 16; i++) {
            CHECK(dstBytes[i] == 0x5A, "blit fill mismatch at byte %zu: 0x%02x", i, dstBytes[i]);
        }
        CHECK(memcmp(dstBytes + 32, srcBytes + 16, 128) == 0, "blit copy mismatch");

        printf("==> [6/9] Verify mock backend command and shader records\n");
        nvd_mock_stats_t stats;
        fn_get_stats(backend, &stats);
        CHECK(stats.buffers_allocated == 2, "expected 2 buffers allocated, got %llu",
              stats.buffers_allocated);
        CHECK(stats.textures_allocated == 1, "expected 1 texture allocated, got %llu",
              stats.textures_allocated);
        CHECK(stats.shaders_compiled == 1, "expected 1 shader compiled, got %llu",
              stats.shaders_compiled);
        CHECK(stats.submissions == 1, "expected 1 submission, got %llu", stats.submissions);
        CHECK(stats.commands_recorded == 3, "expected 3 commands recorded, got %llu",
              stats.commands_recorded);

        nvd_mock_cmd_record_t recs[8];
        size_t nRecs = fn_get_records(backend, recs, 8);
        CHECK(nRecs == 3, "expected 3 records, got %zu", nRecs);

        CHECK(recs[0].type == NVD_CMD_BLIT_COPY_BUFFER, "rec[0] not BLIT_COPY_BUFFER");
        CHECK(recs[0].u.blit_copy.src_gpu_va == srcBuf.gpuAddress &&
                  recs[0].u.blit_copy.src_offset == 16 &&
                  recs[0].u.blit_copy.dst_gpu_va == dstBuf.gpuAddress &&
                  recs[0].u.blit_copy.dst_offset == 32 &&
                  recs[0].u.blit_copy.size == 128,
              "rec[0] blit copy parameters mismatch");

        CHECK(recs[1].type == NVD_CMD_BLIT_FILL_BUFFER, "rec[1] not BLIT_FILL_BUFFER");
        CHECK(recs[1].u.blit_fill.dst_gpu_va == dstBuf.gpuAddress &&
                  recs[1].u.blit_fill.offset == 0 &&
                  recs[1].u.blit_fill.size == 16 &&
                  recs[1].u.blit_fill.value == 0x5A,
              "rec[1] blit fill parameters mismatch");

        CHECK(recs[2].type == NVD_CMD_COMPUTE_DISPATCH, "rec[2] not COMPUTE_DISPATCH");
        CHECK(strcmp(recs[2].u.compute.entry_name, "nvd_test_kernel") == 0,
              "rec[2] entry_name mismatch: %s", recs[2].u.compute.entry_name);
        CHECK(recs[2].u.compute.grid_size[0] == 4 &&
                  recs[2].u.compute.grid_size[1] == 2 &&
                  recs[2].u.compute.grid_size[2] == 1,
              "rec[2] grid_size mismatch");
        CHECK(recs[2].u.compute.threadgroup_size[0] == 32 &&
                  recs[2].u.compute.threadgroup_size[1] == 1 &&
                  recs[2].u.compute.threadgroup_size[2] == 1,
              "rec[2] threadgroup_size mismatch");
        CHECK(recs[2].u.compute.bound_buffer_mask == 0x3U &&
                  recs[2].u.compute.buffer_gpu_vas[0] == srcBuf.gpuAddress &&
                  recs[2].u.compute.buffer_gpu_vas[1] == dstBuf.gpuAddress &&
                  recs[2].u.compute.buffer_offsets[1] == 32,
              "rec[2] buffer bindings mismatch");

        nvd_mock_shader_record_t sRecs[4];
        size_t nSRecs = fn_get_shader_records(backend, sRecs, 4);
        CHECK(nSRecs == 1 && sRecs[0].ir_kind == NVD_SHADER_IR_SPIRV && sRecs[0].valid_header,
              "shader record mismatch");

        if (test_msl_to_sass_pipelines(device, backend, fn_get_shader_records) != EXIT_SUCCESS) {
            return EXIT_FAILURE;
        }

        if (test_nil_texture_layouts(device) != EXIT_SUCCESS) {
            return EXIT_FAILURE;
        }

        if (test_turing_rmapi_command_stream(handle, nvdDeviceClass) != EXIT_SUCCESS) {
            return EXIT_FAILURE;
        }

        if (test_mps_init(nvdDeviceClass) != EXIT_SUCCESS ||
            test_heaps([(id)nvdDeviceClass newOfflineRmapiDevice]) != EXIT_SUCCESS ||
            test_heaps([[(id)nvdDeviceClass alloc] initWithAcceleratorPort:IO_OBJECT_NULL]) != EXIT_SUCCESS)
            return EXIT_FAILURE;
        id<MTLDevice> peer = [(id)nvdDeviceClass newOfflineRmapiDevice];
        if (test_binary_archives((id)peer) != EXIT_SUCCESS ||
            test_resource_spi(device) != EXIT_SUCCESS || test_resource_spi(peer) != EXIT_SUCCESS ||
            test_compositor_spi(nvdDeviceClass, device) != EXIT_SUCCESS ||
            test_wave1(device, peer) != EXIT_SUCCESS || test_wave1(peer, device) != EXIT_SUCCESS)
            return EXIT_FAILURE;

        printf("PASS: all NVDMetal bundle, SM 75 SASS, Mesa nil layout, and Turing QMD/pushbuf assertions succeeded!\n");
    }
    return EXIT_SUCCESS;
}
