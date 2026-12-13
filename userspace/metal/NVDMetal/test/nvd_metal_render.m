/* SPDX-License-Identifier: MIT
 * C597 clear/readback and direct/staged IOSurface composition probe.
 */
#import <Foundation/Foundation.h>
#import <IOKit/IOKitLib.h>
#import <IOSurface/IOSurface.h>
#import <Metal/Metal.h>
#include <dlfcn.h>
#include <objc/runtime.h>
#include <stdio.h>
#include <string.h>
#include "nvd_rmapi_backend.h"

@protocol NVDRenderProbeDevice <MTLDevice>
+ (instancetype)newOfflineRmapiDevice;
- (id<MTLBuffer>)newBufferWithIOSurface:(IOSurfaceRef)surface;
- (id<MTLTexture>)newTextureWithDescriptor:(MTLTextureDescriptor *)descriptor iosurface:(IOSurfaceRef)surface
                                    plane:(NSUInteger)plane slice:(NSUInteger)slice;
- (instancetype)initWithBackend:(nvd_backend_t *)backend ownsBackend:(BOOL)owns;
- (instancetype)initWithAcceleratorPort:(io_service_t)port;
- (nvd_backend_t *)backend;
@end

#define REQUIRE(condition, ...) do { if (!(condition)) { fprintf(stderr, __VA_ARGS__); return 1; } } while (0)

// Inspect the actual sampler backing. getBytes: on an IOSurface texture
// would only test the producer's surface.
@protocol NVDCompositorBuffer <MTLBuffer>
- (IOSurfaceRef)iosurface;
@end

@protocol NVDStagedTexture <MTLTexture>
- (id<NVDCompositorBuffer>)linearBuffer;
- (NSUInteger)linearRowPitch;
- (void)didModifyData;
@end

@interface NVDProbeDrawable : NSObject <MTLDrawable>
@property(nonatomic, copy) dispatch_block_t onPresent;
@property(nonatomic) NSUInteger presentCount;
@property(nonatomic) CFTimeInterval hostTime;
@property(nonatomic) CFTimeInterval duration;
@end

@implementation NVDProbeDrawable
- (NSUInteger)drawableID { return 0; }
- (CFTimeInterval)presentedTime { return 0; }
- (void)addPresentedHandler:(MTLDrawablePresentedHandler)block { (void)block; }
- (void)present
{
    self.presentCount++;
    if (self.onPresent)
        self.onPresent();
}
- (void)presentAtTime:(CFTimeInterval)time
{
    self.hostTime = time;
    [self present];
}
- (void)presentAfterMinimumDuration:(CFTimeInterval)duration
{
    self.duration = duration;
    [self present];
}
@end

static int checkIOSurface(id<MTLDevice> device, id<MTLCommandQueue> queue, BOOL live, void *bundle)
{
    enum { width = 37, height = 19, requestedPitch = 192 };
    NSDictionary *properties = @{
        (__bridge NSString *)kIOSurfaceWidth: @(width),
        (__bridge NSString *)kIOSurfaceHeight: @(height),
        (__bridge NSString *)kIOSurfaceBytesPerElement: @4,
        (__bridge NSString *)kIOSurfaceBytesPerRow: @(requestedPitch),
        (__bridge NSString *)kIOSurfacePixelFormat: @((uint32_t)'BGRA'),
    };
    IOSurfaceRef created = IOSurfaceCreate((__bridge CFDictionaryRef)properties);
    REQUIRE(created, "FAIL: IOSurfaceCreate\n");
    id surfaceOwner = CFBridgingRelease(created);
    IOSurfaceRef surface = (__bridge IOSurfaceRef)surfaceOwner;
    size_t pitch = IOSurfaceGetBytesPerRow(surface);
    REQUIRE(pitch > width * 4 && pitch != 256, "FAIL: probe needs a distinct IOSurface pitch, got %zu\n", pitch);
    REQUIRE(IOSurfaceLock(surface, 0, NULL) == KERN_SUCCESS, "FAIL: surface write lock\n");
    memset(IOSurfaceGetBaseAddress(surface), 0xa5, pitch * height);
    REQUIRE(IOSurfaceUnlock(surface, 0, NULL) == KERN_SUCCESS, "FAIL: surface write unlock\n");

    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
        width:width height:height mipmapped:NO];
    d.usage = MTLTextureUsageRenderTarget;
    d.storageMode = MTLStorageModeShared;
    REQUIRE(![device newTextureWithDescriptor:d iosurface:surface plane:1], "FAIL: nonzero plane accepted\n");
    d.pixelFormat = MTLPixelFormatRGBA8Unorm;
    REQUIRE(![device newTextureWithDescriptor:d iosurface:surface plane:0], "FAIL: format mismatch accepted\n");
    d.pixelFormat = MTLPixelFormatBGRA8Unorm;
    id<MTLTexture> texture = [device newTextureWithDescriptor:d iosurface:surface plane:0];
    REQUIRE(texture && texture.iosurface == surface && texture.iosurfacePlane == 0 && !texture.buffer,
        "FAIL: IOSurface texture metadata texture=%p owner=%p surface=%p format=%08x planes=%zu element=%zux%zu/%zu\n",
        texture, texture.iosurface, surface, IOSurfaceGetPixelFormat(surface), IOSurfaceGetPlaneCount(surface),
        IOSurfaceGetElementWidth(surface), IOSurfaceGetElementHeight(surface), IOSurfaceGetBytesPerElement(surface));
    d.storageMode = MTLStorageModeManaged;
    d.usage = MTLTextureUsageUnknown;
    texture = [device newTextureWithDescriptor:d iosurface:surface plane:0];
    REQUIRE(texture && texture.storageMode == MTLStorageModeManaged && texture.usage == MTLTextureUsageUnknown,
        "FAIL: CAMetalLayer IOSurface descriptor rejected or changed\n");

    MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
    pass.colorAttachments[0].texture = texture;
    pass.colorAttachments[0].loadAction = MTLLoadActionClear;
    pass.colorAttachments[0].storeAction = MTLStoreActionStore;
    pass.colorAttachments[0].clearColor = MTLClearColorMake(1, 0, 0, 1);
    id<MTLCommandBuffer> rejected = [queue commandBuffer];
    Class commandClass = object_getClass(rejected);
    SEL present = @selector(presentDrawable:);
    REQUIRE(commandClass && class_getInstanceMethod(commandClass, present) !=
        class_getInstanceMethod(class_getSuperclass(commandClass), present),
        "FAIL: this NVDMetal bundle predates drawable presentation\n");
    id<MTLRenderCommandEncoder> encoder = [rejected renderCommandEncoderWithDescriptor:pass];
    REQUIRE(encoder, "FAIL: IOSurface encoder\n");
    [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    [encoder endEncoding];
    NVDProbeDrawable *rejectedDrawable = [NVDProbeDrawable new];
    [rejected presentDrawable:rejectedDrawable];
    [rejected commit];
    REQUIRE(rejected.status == MTLCommandBufferStatusError && rejectedDrawable.presentCount == 0,
        "FAIL: invalid surface draw submitted or presented\n");
    uint8_t sentinel[4] = {0};
    [texture getBytes:sentinel bytesPerRow:4 fromRegion:MTLRegionMake2D(0, 0, 1, 1) mipmapLevel:0];
    REQUIRE(sentinel[0] == 0xa5 && sentinel[1] == 0xa5 && sentinel[2] == 0xa5 && sentinel[3] == 0xa5,
        "FAIL: rejected submission updated IOSurface\n");

    id<MTLCommandBuffer> command = [queue commandBuffer];
    encoder = [command renderCommandEncoderWithDescriptor:pass];
    REQUIRE(encoder, "FAIL: IOSurface encoder\n");
    NVDProbeDrawable *drawable = [NVDProbeDrawable new];
    NVDProbeDrawable *timed = [NVDProbeDrawable new];
    NVDProbeDrawable *paced = [NVDProbeDrawable new];
    __block BOOL pixelReady = NO;
    drawable.onPresent = ^{
        if (IOSurfaceLock(surface, kIOSurfaceLockReadOnly, NULL) != KERN_SUCCESS)
            return;
        const uint8_t *pixel = IOSurfaceGetBaseAddress(surface);
        pixelReady = pixel && pixel[0] == 0 && pixel[1] == 0 && pixel[2] == 255 && pixel[3] == 255;
        IOSurfaceUnlock(surface, kIOSurfaceLockReadOnly, NULL);
    };
    [command presentDrawable:drawable];
    [command presentDrawable:timed atTime:3.0];
    [command presentDrawable:paced afterMinimumDuration:0.125];
    REQUIRE(drawable.presentCount == 0 && timed.presentCount == 0 && paced.presentCount == 0,
        "FAIL: presentation ran before commit\n");
    [encoder endEncoding]; [command commit]; [command waitUntilCompleted];
    REQUIRE(command.status == MTLCommandBufferStatusCompleted, "FAIL: IOSurface store: %s\n",
        command.error.localizedDescription.UTF8String ?: "unknown");
    REQUIRE(drawable.presentCount == 1 && timed.presentCount == 1 && paced.presentCount == 1 &&
        pixelReady && timed.hostTime == 3.0 && paced.duration == 0.125,
        "FAIL: drawable presentation did not receive completed IOSurface pixels or timing\n");
    puts("PASS: drawable presentation runs after IOSurface store and skips rejected buffers");
    REQUIRE(IOSurfaceLock(surface, kIOSurfaceLockReadOnly, NULL) == KERN_SUCCESS, "FAIL: surface read lock\n");
    const uint8_t *base = IOSurfaceGetBaseAddress(surface);
    const uint8_t expected[] = {0, 0, 255, 255};
    BOOL valid = base != NULL;
    for (unsigned y = 0; y < height && valid; y++) {
        const uint8_t *row = base + y * pitch;
        for (size_t x = 0; x < pitch; x++) {
            if (row[x] != (x < width * 4 ? expected[x % 4] : 0xa5)) {
                valid = NO;
                break;
            }
        }
    }
    REQUIRE(IOSurfaceUnlock(surface, kIOSurfaceLockReadOnly, NULL) == KERN_SUCCESS, "FAIL: surface read unlock\n");
    REQUIRE(valid, "FAIL: IOSurface pixels or padding\n");
    printf("PASS: %s BGRA clear stored to IOSurface, pitch=%zu, row padding and rejected submission verified\n",
        live ? "LIVE GPU" : "OFFLINE RM mock", pitch);

    // Replace the previous GPU output as another IOSurface producer would.
    // The next pass must blend against these new pixels, not its old staging contents.
    uint8_t background[height][width][4];
    for (unsigned y = 0; y < height; y++) {
        for (unsigned x = 0; x < width; x++) {
            memcpy(background[y][x], (uint8_t[]){128, 0, 0, 128}, 4);
        }
    }
    [texture replaceRegion:MTLRegionMake2D(0, 0, width, height) mipmapLevel:0
        withBytes:background bytesPerRow:sizeof(background[0])];
    NSError *error = nil;
    id<MTLLibrary> library = [device newLibraryWithSource:
        @"#include <metal_stdlib>\nusing namespace metal;\n"
         "vertex float4 surface_vertex(uint i [[vertex_id]], device const float4 *v [[buffer(0)]]) { return v[i]; }\n"
         "fragment float4 surface_fragment() { return float4(0.5, 0, 0, 0.5); }\n"
         "fragment float4 inline_color(constant float4 *c [[buffer(0)]]) { return c[0]; }\n"
         "fragment float4 window_pixel(float4 p [[position]], texture2d<float> t [[texture(0)]], "
         "sampler s [[sampler(0)]]) { return t.sample(s, p.xy * float2(1.0f/37.0f, 1.0f/19.0f)); }\n"
        options:nil error:&error];
    REQUIRE(library, "FAIL: IOSurface shader library: %s\n", error.localizedDescription.UTF8String);
    MTLRenderPipelineDescriptor *pipelineDescriptor = [MTLRenderPipelineDescriptor new];
    pipelineDescriptor.vertexFunction = [library newFunctionWithName:@"surface_vertex"];
    pipelineDescriptor.fragmentFunction = [library newFunctionWithName:@"surface_fragment"];
    MTLRenderPipelineColorAttachmentDescriptor *blend = pipelineDescriptor.colorAttachments[0];
    blend.pixelFormat = MTLPixelFormatBGRA8Unorm;
    blend.blendingEnabled = YES;
    blend.sourceRGBBlendFactor = MTLBlendFactorOne;
    blend.sourceAlphaBlendFactor = MTLBlendFactorOne;
    blend.destinationRGBBlendFactor = MTLBlendFactorOneMinusSourceAlpha;
    blend.destinationAlphaBlendFactor = MTLBlendFactorOneMinusSourceAlpha;
    id<MTLRenderPipelineState> pipeline =
        [device newRenderPipelineStateWithDescriptor:pipelineDescriptor error:&error];
    REQUIRE(pipeline, "FAIL: IOSurface blend pipeline: %s\n", error.localizedDescription.UTF8String);
    const float vertices[3][4] = {{-.75f, -.75f, 0, 1}, {.75f, -.75f, 0, 1}, {0, .75f, 0, 1}};
    id<MTLBuffer> positions = [device newBufferWithBytes:vertices length:sizeof(vertices)
        options:MTLResourceStorageModeShared];
    REQUIRE(positions, "FAIL: IOSurface vertices\n");

    pass.colorAttachments[0].loadAction = MTLLoadActionLoad;
    command = [queue commandBuffer];
    encoder = [command renderCommandEncoderWithDescriptor:pass];
    REQUIRE(encoder, "FAIL: IOSurface load encoder\n");
    [encoder setRenderPipelineState:pipeline];
    [encoder setVertexBuffer:positions offset:0 atIndex:0];
    [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    [encoder endEncoding]; [command commit]; [command waitUntilCompleted];
    REQUIRE(command.status == MTLCommandBufferStatusCompleted, "FAIL: IOSurface load/blend/store: %s\n",
        command.error.localizedDescription.UTF8String ?: "unknown");
    REQUIRE(IOSurfaceLock(surface, kIOSurfaceLockReadOnly, NULL) == KERN_SUCCESS, "FAIL: surface blend lock\n");
    base = IOSurfaceGetBaseAddress(surface);
    valid = base != NULL;
    size_t composited = 0;
    BOOL centerComposited = NO;
    for (unsigned y = 0; y < height && valid; y++) {
        const uint8_t *row = base + y * pitch;
        for (unsigned x = 0; x < width; x++) {
            const uint8_t *pixel = row + x * 4;
            BOOL blended = live && pixel[0] >= 63 && pixel[0] <= 64 && pixel[1] == 0 &&
                pixel[2] >= 127 && pixel[2] <= 128 && pixel[3] >= 191 && pixel[3] <= 192;
            if (blended) {
                composited++;
                if (x == width / 2 && y == height / 2)
                    centerComposited = YES;
            } else if (memcmp(pixel, background[y][x], 4)) {
                valid = NO;
            }
        }
        for (size_t x = width * 4; x < pitch; x++)
            valid = valid && row[x] == 0xa5;
    }
    REQUIRE(IOSurfaceUnlock(surface, kIOSurfaceLockReadOnly, NULL) == KERN_SUCCESS, "FAIL: surface blend unlock\n");
    REQUIRE(valid && (!live || (centerComposited && composited > 150 && composited < 250)),
        "FAIL: IOSurface loaded blend pixels, center=%d count=%zu\n", centerComposited, composited);
    printf("PASS: %s IOSurface load/blend/store, %zu blended pixels\n",
        live ? "LIVE GPU" : "OFFLINE RM mock (no rasterization)", composited);

    // Two independently changing window surfaces, clipped to alternating
    // strips of the drawable. Inputs change after encoding on every frame.
    d.usage = MTLTextureUsageShaderWrite;
    REQUIRE([device newTextureWithDescriptor:d iosurface:surface plane:0], "FAIL: ShaderWrite IOSurface usage\n");
    d.usage = MTLTextureUsageShaderRead;
    id<MTLTexture> alias = [device newTextureWithDescriptor:d iosurface:surface plane:0];
    // Deliberately use a source pitch distinct from both the drawable's
    // 192 bytes and the staging buffer's 256. Request two complete pages.
    NSMutableDictionary *aligned = [properties mutableCopy];
    aligned[(__bridge NSString *)kIOSurfaceBytesPerRow] = @384;
    aligned[(__bridge NSString *)kIOSurfaceAllocSize] = @8192;
    id<NVDStagedTexture> layers[2];
    for (unsigned i = 0; i < 2; i++) {
        IOSurfaceRef layer = IOSurfaceCreate((__bridge CFDictionaryRef)(i ? properties : aligned));
        REQUIRE(layer, "FAIL: layer allocation\n");
        d.usage = MTLTextureUsageShaderRead | (i ? MTLTextureUsageRenderTarget : 0);
        layers[i] = (id)[device newTextureWithDescriptor:d iosurface:layer plane:0];
        CFRelease(layer);
        REQUIRE(layers[i] && layers[i].linearBuffer.contents, "FAIL: layer allocation\n");
    }
    id<NVDStagedTexture> first = layers[0];
    BOOL direct = first.linearBuffer.contents == IOSurfaceGetBaseAddress(first.iosurface);
    REQUIRE(layers[1].linearBuffer.contents != IOSurfaceGetBaseAddress(layers[1].iosurface) &&
        [(id<NVDStagedTexture>)alias linearBuffer].contents != IOSurfaceGetBaseAddress(surface),
        "FAIL: writable or misaligned surface imported\n");
    if (direct)
        REQUIRE(first.linearRowPitch == 384 && first.linearBuffer.length == 8192,
            "FAIL: imported pitch or full mapping size\n");
    id<NVDStagedTexture> stagedAlias = (id)[device newTextureWithDescriptor:d iosurface:first.iosurface plane:0];
    REQUIRE(stagedAlias && stagedAlias.linearBuffer.contents != IOSurfaceGetBaseAddress(first.iosurface),
        "FAIL: writable alias must remain staged\n");
    if (!live) {
        REQUIRE(first.linearBuffer.iosurface == first.iosurface && !stagedAlias.linearBuffer.iosurface &&
                ![(id<NVDRenderProbeDevice>)device newBufferWithIOSurface:first.iosurface],
                "FAIL: read-only sample import exposed as general-purpose storage\n");
        for (id<NVDStagedTexture> tex in @[first, stagedAlias]) {
            id<MTLTexture> view = [tex newTextureViewWithPixelFormat:tex.pixelFormat];
            REQUIRE(view.iosurface == tex.iosurface &&
                    [view setPurgeableState:MTLPurgeableStateVolatile] == MTLPurgeableStateNonVolatile &&
                    [tex.linearBuffer setPurgeableState:MTLPurgeableStateKeepCurrent] == MTLPurgeableStateVolatile &&
                    [tex setPurgeableState:MTLPurgeableStateNonVolatile] == MTLPurgeableStateVolatile,
                    "FAIL: IOSurface view purge state\n");
            [tex didModifyData];
        }
        const void *(*lookup)(const nvd_backend_t *, uint64_t, size_t) =
            dlsym(bundle, "nvd_rmapi_backend_gpu_va_to_cpu");
        nvd_backend_t *backend = [(id<NVDRenderProbeDevice>)device backend];
        REQUIRE(direct && lookup && lookup(backend, first.linearBuffer.gpuAddress, 8192) ==
            IOSurfaceGetBaseAddress(first.iosurface), "FAIL: direct mock VA lookup\n");
        uint64_t retired;
        @autoreleasepool {
            d.usage = MTLTextureUsageShaderRead;
            id<NVDStagedTexture> temporary = (id)[device newTextureWithDescriptor:d iosurface:first.iosurface plane:0];
            id<MTLBuffer> held = temporary.linearBuffer;
            retired = held.gpuAddress;
            temporary = nil;
            REQUIRE(retired && lookup(backend, retired, 8192) == held.contents, "FAIL: import lifetime\n");
            held = nil;
        }
        REQUIRE(!lookup(backend, retired, 1), "FAIL: import mapping leaked after release\n");
    }
    printf("PASS: %s sampler input, writable targets staged\n",
        !live ? "OFFLINE direct mock" : direct ? "LIVE direct" : "LIVE staged fallback");
    id<MTLSamplerState> nearest = [device newSamplerStateWithDescriptor:[MTLSamplerDescriptor new]];
    pipelineDescriptor.fragmentFunction = [library newFunctionWithName:@"window_pixel"];
    pipeline = [device newRenderPipelineStateWithDescriptor:pipelineDescriptor error:&error];
    REQUIRE(alias && nearest && pipeline, "FAIL: compositor pipeline: %s\n", error.localizedDescription.UTF8String);
    const float quad[4][4] = {{-1,-1,0,1},{1,-1,0,1},{-1,1,0,1},{1,1,0,1}};
    positions = [device newBufferWithBytes:quad length:sizeof(quad) options:MTLResourceStorageModeShared];
    REQUIRE(positions, "FAIL: layer vertices\n");
    pass.colorAttachments[0].loadAction = MTLLoadActionClear;
    pass.colorAttachments[0].clearColor = MTLClearColorMake(0,0,0,1);
    for (unsigned frame = 0; frame < 4; frame++) {
        // The last two submissions must leave the previous frame untouched.
        BOOL bad = frame >= 2;
        unsigned draws = frame == 3 ? 29 : 28;
        command = [queue commandBuffer];
        encoder = [command renderCommandEncoderWithDescriptor:pass];
        REQUIRE(encoder, "FAIL: layer encoder\n");
        [encoder setRenderPipelineState:pipeline];
        [encoder setVertexBuffer:positions offset:0 atIndex:0];
        [encoder setFragmentSamplerState:nearest atIndex:0];
        for (unsigned i = 0; i < draws; i++) {
            id<MTLTexture> input = i == 2 ? stagedAlias : layers[i % 2];
            [encoder setFragmentTexture:(frame == 2 && i == 1) ? alias : input atIndex:0];
            [encoder setScissorRect:(MTLScissorRect){i,0,i == 27 ? width - i : 1,height}];
            [encoder drawPrimitives:MTLPrimitiveTypeTriangleStrip vertexStart:0 vertexCount:4];
        }
        [encoder endEncoding];
        uint8_t before[height][width][4];
        [texture getBytes:before bytesPerRow:sizeof(before[0]) fromRegion:MTLRegionMake2D(0,0,width,height) mipmapLevel:0];
        for (unsigned i = 0; i < 2; i++) {
            IOSurfaceRef src = layers[i].iosurface;
            REQUIRE(IOSurfaceLock(src, 0, NULL) == KERN_SUCCESS, "FAIL: producer lock\n");
            uint8_t *addr = IOSurfaceGetBaseAddress(src);
            for (unsigned y = 0; y < height; y++) {
                uint8_t *row = addr + y * IOSurfaceGetBytesPerRow(src);
                for (unsigned x = 0; x < width; x++)
                    memcpy(row + 4*x, (uint8_t[]){x, y, 20 + i*100 + frame, 255}, 4);
            }
            REQUIRE(IOSurfaceUnlock(src, 0, NULL) == KERN_SUCCESS, "FAIL: producer unlock\n");
        }
        NVDProbeDrawable *output = [NVDProbeDrawable new];
        [command presentDrawable:output];
        [command commit];
        [command waitUntilCompleted];
        uint8_t after[height][width][4];
        [texture getBytes:after bytesPerRow:sizeof(after[0]) fromRegion:MTLRegionMake2D(0,0,width,height) mipmapLevel:0];
        if (bad) {
            REQUIRE(command.status == MTLCommandBufferStatusError && command.error && !output.presentCount &&
                !memcmp(before, after, sizeof(before)), "FAIL: feedback alias or over-budget batch published\n");
            continue;
        }
        REQUIRE(command.status == MTLCommandBufferStatusCompleted && output.presentCount == 1,
            "FAIL: layer submission %s\n", command.error.localizedDescription.UTF8String);
        for (unsigned y = 0; y < height; y++) for (unsigned x = 0; x < width; x++) {
            for (unsigned i = 0; i < 2; i++) {
                uint8_t pixel[] = {x, y, 20 + i*100 + frame, 255};
                id<NVDStagedTexture> staged = i ? layers[1] : stagedAlias;
                const uint8_t *pixels = staged.linearBuffer.contents;
                REQUIRE(!memcmp(pixels + y*staged.linearRowPitch + 4*x, pixel, 4),
                    "FAIL: stale staged source %u at %u,%u\n", i, x, y);
                if (live && i == (x < 27 ? x % 2 : 1))
                    REQUIRE(!memcmp(after[y][x], pixel, 4), "FAIL: layer pixel %u,%u\n", x, y);
            }
        }
    }
    printf("PASS: %s two changing IOSurface inputs, 28 clipped strips, alias and batch-limit rejection\n",
        live ? "LIVE GPU pixel comparison" : "OFFLINE staging and encoding only");
    if (!live) {
        // Interleave two staged outputs, then revisit the first. A failed
        // pass using a nonzero aliased input must suppress both stores.
        id<MTLTexture> targets[] = {texture, layers[1]};
        const uint32_t expected[] = {0xffff0000, 0xff00ff00}; // little-endian BGRA
        for (unsigned frame = 0; frame < 3; frame++) {
            command = [queue commandBuffer];
            for (unsigned n = 0; n < 3; n++) {
                pass.colorAttachments[0].texture = targets[n % 2];
                pass.colorAttachments[0].loadAction = n == 2 || (n == 1 && frame == 1)
                    ? MTLLoadActionLoad : MTLLoadActionClear;
                pass.colorAttachments[0].clearColor = frame == 2 ? MTLClearColorMake(0,0,1,1) :
                    MTLClearColorMake(n == 0, n == 1, 0, 1);
                encoder = [command renderCommandEncoderWithDescriptor:pass];
                REQUIRE(encoder, "FAIL: multi-pass encoder %u\n", n);
                if (n == 2) {
                    [encoder setRenderPipelineState:pipeline];
                    [encoder setVertexBuffer:positions offset:0 atIndex:0];
                    [encoder setFragmentTexture:first atIndex:0];
                    [encoder setFragmentSamplerState:nearest atIndex:0];
                    [encoder setFragmentTexture:frame == 2 ? targets[1] : stagedAlias atIndex:7];
                    [encoder setFragmentSamplerState:nearest atIndex:7];
                    [encoder drawPrimitives:MTLPrimitiveTypeTriangleStrip vertexStart:0 vertexCount:4];
                }
                [encoder endEncoding];
            }
            // An external update after encoding must reach a first-use load.
            uint32_t external = 0xff123456;
            if (frame == 1)
                [targets[1] replaceRegion:MTLRegionMake2D(0,0,1,1) mipmapLevel:0 withBytes:&external bytesPerRow:4];
            NVDProbeDrawable *drawable = [NVDProbeDrawable new];
            [command presentDrawable:drawable];
            [command commit];
            REQUIRE(command.status == (frame == 2 ? MTLCommandBufferStatusError : MTLCommandBufferStatusCompleted) &&
                    drawable.presentCount == (frame != 2), "FAIL: multi-output status or presentation\n");
            for (unsigned t = 0; t < 2; t++) {
                uint32_t readback[height][width] = {0};
                [targets[t] getBytes:readback bytesPerRow:sizeof(readback[0])
                    fromRegion:MTLRegionMake2D(0,0,width,height) mipmapLevel:0];
                for (unsigned y = 0; y < height; y++) for (unsigned x = 0; x < width; x++)
                    REQUIRE(readback[y][x] == (t && frame && !x && !y ? external : expected[t]),
                        "FAIL: frame %u output %u at %u,%u\n", frame, t, x, y);
            }
        }
        puts("PASS: OFFLINE three passes, two IOSurface outputs, commit-time load and alias rejection");
        pass.colorAttachments[0].loadAction = MTLLoadActionClear;
        // Check device-created texture uploads against pitched GPU backing,
        // independently of the IOSurface staging path.
        for (unsigned variant = 0; variant < 2; variant++) {
            d.usage = variant ? MTLTextureUsageShaderRead : MTLTextureUsageUnknown;
            d.pixelFormat = variant ? MTLPixelFormatRGBA8Unorm : MTLPixelFormatBGRA8Unorm;
            id<NVDStagedTexture> src = (id)[device newTextureWithDescriptor:d];
            REQUIRE(src.linearBuffer.contents && !src.buffer && !src.bufferBytesPerRow && !src.iosurface,
                "FAIL: expected device-owned GPU backing\n");
            uint8_t rows[height][width][4];
            for (unsigned y = 0; y < height; y++) memset(rows[y], y+1, sizeof(rows[y]));
            [src replaceRegion:MTLRegionMake2D(0,0,width,height) mipmapLevel:0 withBytes:rows bytesPerRow:sizeof(rows[0])];
            const uint8_t *base = src.linearBuffer.contents;
            for (unsigned y = 0; y < height; y++)
                REQUIRE(!memcmp(base + src.linearRowPitch*y, rows[y], sizeof(rows[y])), "FAIL: pitched upload\n");
            command = [queue commandBuffer];
            encoder = [command renderCommandEncoderWithDescriptor:pass];
            [encoder setRenderPipelineState:pipeline];
            [encoder setVertexBuffer:positions offset:0 atIndex:0];
            [encoder setFragmentSamplerState:nearest atIndex:0];
            [encoder setFragmentTexture:src atIndex:0];
            [encoder drawPrimitives:MTLPrimitiveTypeTriangleStrip vertexStart:0 vertexCount:4];
            [encoder endEncoding]; [command commit];
            REQUIRE(command.status == MTLCommandBufferStatusCompleted, "FAIL: device texture encoding\n");
        }
        puts("PASS: OFFLINE device texture uploads, GPU backing and sampler encoding");
    }
    // Offset viewport intersected with a scissor. Preserve all pixels outside
    // that intersection. The encoder must snapshot both inline arguments.
    pipelineDescriptor.fragmentFunction = [library newFunctionWithName:@"inline_color"];
    pipeline = [device newRenderPipelineStateWithDescriptor:pipelineDescriptor error:&error];
    REQUIRE(pipeline, "FAIL: inline pipeline: %s\n", error.localizedDescription.UTF8String);
    uint8_t prior[height][width][4], result[height][width][4];
    [texture getBytes:prior bytesPerRow:sizeof(prior[0]) fromRegion:MTLRegionMake2D(0,0,width,height) mipmapLevel:0];
    pass.colorAttachments[0].loadAction = MTLLoadActionLoad;
    command = [queue commandBufferWithUnretainedReferences];
    @autoreleasepool {
        encoder = [command renderCommandEncoderWithDescriptor:pass];
        REQUIRE(encoder, "FAIL: offset viewport encoder\n");
        [encoder setRenderPipelineState:pipeline];
        [encoder setViewport:(MTLViewport){7,4,18,10,0,1}];
        [encoder setScissorRect:(MTLScissorRect){10,2,20,10}];
        float copy[4][4], color[] = {0,1,0,1};
        memcpy(copy, quad, sizeof(copy));
        [encoder setVertexBytes:copy length:sizeof(copy) atIndex:0];
        [encoder setFragmentBytes:color length:sizeof(color) atIndex:0];
        memset(copy, 0, sizeof(copy));
        memset(color, 0, sizeof(color));
        [encoder drawPrimitives:MTLPrimitiveTypeTriangleStrip vertexStart:0 vertexCount:4];
        [encoder endEncoding];
        encoder = nil;
    }
    [command commit]; [command waitUntilCompleted];
    REQUIRE(command.status == MTLCommandBufferStatusCompleted, "FAIL: offset viewport submission: %s\n",
        command.error.localizedDescription.UTF8String);
    [texture getBytes:result bytesPerRow:sizeof(result[0]) fromRegion:MTLRegionMake2D(0,0,width,height) mipmapLevel:0];
    const uint8_t green[] = {0,255,0,255};
    for (unsigned y = 0; y < height; y++) for (unsigned x = 0; x < width; x++) {
        BOOL covered = live && x >= 10 && x < 25 && y >= 4 && y < 12;
        REQUIRE(!memcmp(result[y][x], covered ? green : prior[y][x], 4),
            "FAIL: viewport pixel %u,%u = %u,%u,%u,%u\n", x,y,
            result[y][x][0], result[y][x][1], result[y][x][2], result[y][x][3]);
    }
    puts(live ? "PASS: LIVE GPU offset viewport, inline VS/FS data, 120 green and 583 preserved pixels"
              : "PASS: OFFLINE offset viewport and inline VS/FS encoding, no rasterization");
    return 0;
}

static int checkClear(id<MTLCommandQueue> queue, id<MTLTexture> texture, MTLClearColor color)
{
    MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
    pass.colorAttachments[0].texture = texture;
    pass.colorAttachments[0].loadAction = MTLLoadActionClear;
    pass.colorAttachments[0].storeAction = MTLStoreActionStore;
    pass.colorAttachments[0].clearColor = color;
    id<MTLCommandBuffer> command = [queue commandBuffer];
    id<MTLRenderCommandEncoder> encoder = [command renderCommandEncoderWithDescriptor:pass];
    REQUIRE(encoder, "FAIL: clear encoder for format %lu usage %#lx\n", texture.pixelFormat, texture.usage);
    [encoder endEncoding];
    [command commit];
    [command waitUntilCompleted];
    REQUIRE(command.status == MTLCommandBufferStatusCompleted, "FAIL: clear %s\n",
            command.error.localizedDescription.UTF8String);
    return 0;
}

static int checkIOSurfaceDescriptorMatrix(id<NVDRenderProbeDevice> device, id<MTLCommandQueue> queue, void *bundle)
{
    NSDictionary *properties = @{
        (__bridge NSString *)kIOSurfaceWidth: @54,
        (__bridge NSString *)kIOSurfaceHeight: @54,
        (__bridge NSString *)kIOSurfaceBytesPerElement: @4,
        (__bridge NSString *)kIOSurfaceBytesPerRow: @256,
        (__bridge NSString *)kIOSurfaceAllocSize: @16384,
        (__bridge NSString *)kIOSurfacePixelFormat: @((uint32_t)'BGRA'),
    };
    id owner = CFBridgingRelease(IOSurfaceCreate((__bridge CFDictionaryRef)properties));
    IOSurfaceRef surface = (__bridge IOSurfaceRef)owner;
    REQUIRE(surface && IOSurfaceGetBytesPerRow(surface) == 256 && IOSurfaceGetAllocSize(surface) >= 16384,
            "FAIL: 54x54 IOSurface layout\n");
    REQUIRE(!IOSurfaceLock(surface, 0, NULL), "FAIL: matrix lock\n");
    memset(IOSurfaceGetBaseAddress(surface), 0xa5, 16384);
    REQUIRE(!IOSurfaceUnlock(surface, 0, NULL), "FAIL: matrix unlock\n");
    MTLTextureDescriptor *d = [MTLTextureDescriptor
        texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm width:54 height:54 mipmapped:NO];
    const MTLTextureUsage usages[] = {0, 0x5, MTLTextureUsageShaderWrite, 0x10000,
        MTLTextureUsageRenderTarget | MTLTextureUsagePixelFormatView | 0x20000, 0x10007};
    for (NSNumber *mode in @[@(MTLStorageModePrivate), @(MTLStorageModeManaged), @(MTLStorageModeShared)])
    for (NSNumber *format in @[@(MTLPixelFormatBGRA8Unorm), @(MTLPixelFormatBGRA8Unorm_sRGB)])
    for (NSUInteger i = 0; i < sizeof(usages) / sizeof(usages[0]); i++) @autoreleasepool {
        d.storageMode = mode.unsignedIntegerValue;
        d.pixelFormat = format.unsignedIntegerValue;
        d.usage = usages[i];
        id<NVDStagedTexture> t = (id)[device newTextureWithDescriptor:d iosurface:surface plane:0];
        REQUIRE(t && t.storageMode == d.storageMode && t.usage == usages[i] && t.pixelFormat == d.pixelFormat &&
                t.width == 54 && t.height == 54 && t.iosurfacePlane == 0 && t.iosurface == surface &&
                !t.buffer && t.linearBuffer.storageMode == MTLStorageModeShared && t.linearRowPitch == 256 &&
                t.linearBuffer.contents && t.linearBuffer.contents != IOSurfaceGetBaseAddress(surface),
                "FAIL: BGRA mode=%lu usage=%#lx format=%lu\n", d.storageMode, d.usage, d.pixelFormat);
        if (d.usage == MTLTextureUsageShaderWrite) continue;
        if (checkClear(queue, t, MTLClearColorMake(0.5, 0, 0, 1))) return 1;
        REQUIRE(!IOSurfaceLock(surface, kIOSurfaceLockReadOnly, NULL), "FAIL: read lock\n");
        const uint8_t *base = IOSurfaceGetBaseAddress(surface);
        uint8_t expected[] = {0, 0, d.pixelFormat == MTLPixelFormatBGRA8Unorm ? 128 : 188, 255};
        BOOL ok = YES;
        for (NSUInteger k = 0; k < 16384; k++)
            if (base[k] != (k / 256 < 54 && k % 256 < 216 ? expected[k % 4] : 0xa5)) { ok = NO; break; }
        REQUIRE(!IOSurfaceUnlock(surface, kIOSurfaceLockReadOnly, NULL) && ok,
                "FAIL: 54x54 color or padding format=%lu\n", d.pixelFormat);
    }
    REQUIRE([device newTextureWithDescriptor:d iosurface:surface plane:0 slice:0] &&
            ![device newTextureWithDescriptor:d iosurface:surface plane:0 slice:1], "FAIL: slice forwarding\n");
    d.width = 53;
    REQUIRE(![device newTextureWithDescriptor:d iosurface:surface plane:0], "FAIL: mismatched width\n");
    d.width = 54;
    nvd_backend_t *(*reject)(uint32_t) = dlsym(bundle, "nvd_rmapi_backend_create_mock_rejecting_class");
    const char *(*error)(void) = dlsym(bundle, "nvd_rmapi_backend_last_error");
    REQUIRE(reject && error, "FAIL: mock fault injection unavailable\n");
    // nvd_rmapi_backend.c NVD_RM_CLASS_MEMORY_SYSTEM. The next allocation must recover.
    id<NVDRenderProbeDevice> failing = [[NSClassFromString(@"NVDMTLDevice") alloc]
        initWithBackend:reject(0x003e) ownsBackend:YES];
    REQUIRE(failing && ![failing newTextureWithDescriptor:d iosurface:surface plane:0] &&
            strstr(error(), "system memory allocation") && strstr(error(), "0x00000056"),
            "FAIL: shared allocation rejection %s\n", error());
    REQUIRE([failing newTextureWithDescriptor:d iosurface:surface plane:0], "FAIL: allocation retry\n");
    puts("PASS: 36 staged 54x54 BGRA/sRGB descriptors, private/managed/shared, 0x5, ShaderWrite, SPI, padding, slice and RM failure/retry");
    return 0;
}

static int checkSurfaceFormats(id<MTLDevice> device, id<MTLCommandQueue> queue, void *bundle)
{
    bool (*descriptor)(uint64_t, uint32_t, uint32_t, uint32_t, uint32_t, uint32_t *) =
        dlsym(bundle, "nvd_nil_linear_texture_descriptor");
    // Expected bytes for opaque red per CoreVideo/CVPixelBuffer.h.
    const struct { OSType code; MTLPixelFormat pixel; NSUInteger bytes; uint64_t red; } cases[] = {
        {'RGBA', MTLPixelFormatRGBA8Unorm_sRGB, 4, 0xff0000ff},
        {'RGhA', MTLPixelFormatRGBA16Float, 8, 0x3c00000000003c00ULL},
        {'L008', MTLPixelFormatR8Unorm, 1, 255}, {'L008', MTLPixelFormatA8Unorm, 1, 255},
        {'l10r', MTLPixelFormatBGR10A2Unorm, 4, 0xfff00000},
        {'l10r', MTLPixelFormatRGB10A2Unorm, 4, 0xfff00000},
        {'R10k', MTLPixelFormatRGB10A2Unorm, 4, 0xc0ff},
        {'w30r', MTLPixelFormatBGR10A2Unorm, 4, 0x3ff00000},
    };
    for (unsigned i = 0; i < sizeof(cases)/sizeof(cases[0]); i++) @autoreleasepool {
        NSUInteger bytes = cases[i].bytes;
        NSDictionary *props = @{(__bridge NSString *)kIOSurfaceWidth:@37, (__bridge NSString *)kIOSurfaceHeight:@3,
            (__bridge NSString *)kIOSurfaceBytesPerElement:@(bytes), (__bridge NSString *)kIOSurfaceBytesPerRow:@320,
            (__bridge NSString *)kIOSurfacePixelFormat:@(cases[i].code)};
        id owner = CFBridgingRelease(IOSurfaceCreate((__bridge CFDictionaryRef)props));
        IOSurfaceRef s = (__bridge IOSurfaceRef)owner;
        MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:cases[i].pixel
            width:37 height:3 mipmapped:NO];
        d.usage = 0x10007;
        id<NVDStagedTexture> t = (id)[device newTextureWithDescriptor:d iosurface:s plane:0];
        uint32_t tic[8];
        REQUIRE(t && descriptor && descriptor(t.linearBuffer.gpuAddress, 37, 3, (uint32_t)t.linearRowPitch,
                (uint32_t)d.pixelFormat, tic), "FAIL: format %u allocation or TIC\n", i);
        if (checkClear(queue, t, MTLClearColorMake(1, 0, 0, 1))) return 1;
        REQUIRE(!IOSurfaceLock(s, kIOSurfaceLockReadOnly, NULL), "FAIL: format lock\n");
        const uint8_t *last = (uint8_t *)IOSurfaceGetBaseAddress(s) + 2 * IOSurfaceGetBytesPerRow(s) + 36 * bytes;
        BOOL ok = !memcmp(last, &cases[i].red, bytes);
        REQUIRE(!IOSurfaceUnlock(s, kIOSurfaceLockReadOnly, NULL) && ok, "FAIL: format %u clear\n", i);
        id<MTLBuffer> out = [device newBufferWithLength:16 options:MTLResourceStorageModeShared];
        memset(out.contents, 0xa5, 16);
        id<MTLCommandBuffer> cmd = [queue commandBuffer];
        id<MTLBlitCommandEncoder> blit = [cmd blitCommandEncoder];
        [blit copyFromTexture:t sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(36, 2, 0)
            sourceSize:MTLSizeMake(1, 1, 1) toBuffer:out destinationOffset:0 destinationBytesPerRow:bytes
            destinationBytesPerImage:0];
        [blit endEncoding]; [cmd commit]; [cmd waitUntilCompleted];
        REQUIRE(cmd.status == MTLCommandBufferStatusCompleted && !memcmp(out.contents, t.linearBuffer.contents, bytes)
                && ((uint8_t *)out.contents)[bytes] == 0xa5, "FAIL: format %u blit or guard\n", i);
    }
    puts("PASS: sRGB RGBA, half float, R8/A8 and packed 10-bit IOSurface clear, TIC and guarded blit");
    return 0;
}

static int checkSurfacePlanes(id<MTLDevice> device, id<MTLCommandQueue> queue)
{
    for (NSUInteger count = 1; count <= 2; count++) @autoreleasepool {
        NSMutableArray *planes = [NSMutableArray array];
        for (NSUInteger i = 0; i < count; i++)
            [planes addObject:@{(__bridge NSString *)kIOSurfacePlaneWidth:@5,
                (__bridge NSString *)kIOSurfacePlaneHeight:@3, (__bridge NSString *)kIOSurfacePlaneBytesPerElement:@4,
                (__bridge NSString *)kIOSurfacePlaneBytesPerRow:@64, (__bridge NSString *)kIOSurfacePlaneOffset:@(4096*(i+1)),
                (__bridge NSString *)kIOSurfacePlaneSize:@4096}];
        NSDictionary *props = @{(__bridge NSString *)kIOSurfaceWidth:@5, (__bridge NSString *)kIOSurfaceHeight:@3,
            (__bridge NSString *)kIOSurfacePixelFormat:@((uint32_t)'BGRA'), (__bridge NSString *)kIOSurfaceAllocSize:@12288,
            (__bridge NSString *)kIOSurfacePlaneInfo:planes};
        id owner = CFBridgingRelease(IOSurfaceCreate((__bridge CFDictionaryRef)props));
        IOSurfaceRef s = (__bridge IOSurfaceRef)owner;
        REQUIRE(s && IOSurfaceGetPlaneCount(s) == count && !IOSurfaceLock(s, 0, NULL), "FAIL: plane creation\n");
        uint8_t *base = IOSurfaceGetBaseAddress(s);
        memset(base, 0x5a, 12288);
        REQUIRE(!IOSurfaceUnlock(s, 0, NULL), "FAIL: plane unlock\n");
        MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
            width:5 height:3 mipmapped:NO];
        d.usage = 0x5;
        id<MTLTexture> t = [device newTextureWithDescriptor:d iosurface:s plane:count-1];
        REQUIRE(t && t.iosurfacePlane == count-1 && ![device newTextureWithDescriptor:d iosurface:s plane:count],
                "FAIL: plane metadata\n");
        if (checkClear(queue, t, MTLClearColorMake(1, 1, 1, 1))) return 1;
        REQUIRE(!IOSurfaceLock(s, kIOSurfaceLockReadOnly, NULL), "FAIL: plane lock\n");
        BOOL ok = YES;
        for (NSUInteger k = 0; k < 12288; k++) {
            NSUInteger offset = k - count * 4096;
            if (base[k] != (offset < 192 && offset % 64 < 20 ? 0xff : 0x5a)) { ok = NO; break; }
        }
        REQUIRE(!IOSurfaceUnlock(s, kIOSurfaceLockReadOnly, NULL) && ok, "FAIL: plane offset or padding\n");
    }
    puts("PASS: explicit one- and two-plane offsets, untouched neighbors and padding");
    return 0;
}

static int checkMRTClearAndDepthPass(id<MTLDevice> device, id<MTLCommandQueue> queue)
{
    /* Verify 4-target MRT clear with heterogeneous renderable color formats
     * (RGBA8Unorm, BGRA8Unorm, RGBA16Float, R32Float) + Depth32Float_Stencil8. */
    enum { W = 16, H = 8 };
    const MTLPixelFormat fmts[4] = {
        MTLPixelFormatRGBA8Unorm, MTLPixelFormatBGRA8Unorm,
        MTLPixelFormatRGBA16Float, MTLPixelFormatR32Float,
    };
    const MTLClearColor clears[4] = {
        MTLClearColorMake(1, 0, 0, 1),
        MTLClearColorMake(0, 1, 0, 1),
        MTLClearColorMake(0.5, 0.25, 0.75, 1),
        MTLClearColorMake(0.625, 0, 0, 1),
    };
    id<MTLTexture> rts[4];
    MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
    for (unsigned i = 0; i < 4; i++) {
        MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:fmts[i]
            width:W height:H mipmapped:NO];
        td.usage = MTLTextureUsageRenderTarget;
        td.storageMode = MTLStorageModeShared;
        rts[i] = [device newTextureWithDescriptor:td];
        REQUIRE(rts[i], "FAIL: MRT color target %u creation\n", i);
        pass.colorAttachments[i].texture = rts[i];
        pass.colorAttachments[i].loadAction = MTLLoadActionClear;
        pass.colorAttachments[i].storeAction = MTLStoreActionStore;
        pass.colorAttachments[i].clearColor = clears[i];
    }
    MTLTextureDescriptor *dsd = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatDepth32Float_Stencil8
        width:W height:H mipmapped:NO];
    dsd.usage = MTLTextureUsageRenderTarget;
    dsd.storageMode = MTLStorageModePrivate;
    id<MTLTexture> ds = [device newTextureWithDescriptor:dsd];
    REQUIRE(ds, "FAIL: MRT depth/stencil target creation\n");
    pass.depthAttachment.texture = ds;
    pass.depthAttachment.loadAction = MTLLoadActionClear;
    pass.depthAttachment.storeAction = MTLStoreActionDontCare;
    pass.depthAttachment.clearDepth = 1.0;
    pass.stencilAttachment.texture = ds;
    pass.stencilAttachment.loadAction = MTLLoadActionClear;
    pass.stencilAttachment.storeAction = MTLStoreActionDontCare;
    pass.stencilAttachment.clearStencil = 0;

    id<MTLCommandBuffer> cmd = [queue commandBuffer];
    id<MTLRenderCommandEncoder> enc = [cmd renderCommandEncoderWithDescriptor:pass];
    REQUIRE(enc, "FAIL: MRT+DS render encoder\n");
    [enc endEncoding];
    [cmd commit];
    [cmd waitUntilCompleted];
    REQUIRE(cmd.status == MTLCommandBufferStatusCompleted, "FAIL: MRT+DS clear commit: %s\n",
            cmd.error.localizedDescription.UTF8String ?: "unknown");

    uint8_t px0[4] = {0}, px1[4] = {0};
    float px3 = 0.0f;
    [rts[0] getBytes:px0 bytesPerRow:4 fromRegion:MTLRegionMake2D(0, 0, 1, 1) mipmapLevel:0];
    [rts[1] getBytes:px1 bytesPerRow:4 fromRegion:MTLRegionMake2D(0, 0, 1, 1) mipmapLevel:0];
    [rts[3] getBytes:&px3 bytesPerRow:4 fromRegion:MTLRegionMake2D(0, 0, 1, 1) mipmapLevel:0];
    REQUIRE(px0[0] == 255 && px0[1] == 0 && px0[2] == 0 && px0[3] == 255 &&
            px1[0] == 0 && px1[1] == 255 && px1[2] == 0 && px1[3] == 255 &&
            px3 == 0.625f,
            "FAIL: MRT readback mismatch (rt0=%u,%u,%u,%u rt1=%u,%u,%u,%u rt3=%f)\n",
            px0[0], px0[1], px0[2], px0[3], px1[0], px1[1], px1[2], px1[3], px3);

    /* Duplicate/aliased color targets in the same render pass must be rejected. */
    MTLRenderPassDescriptor *dup = [pass copy];
    dup.colorAttachments[2].texture = rts[0];
    cmd = [queue commandBuffer];
    enc = [cmd renderCommandEncoderWithDescriptor:dup];
    [enc endEncoding];
    [cmd commit];
    REQUIRE(cmd.status == MTLCommandBufferStatusError, "FAIL: aliased MRT targets accepted\n");

    puts("PASS: OFFLINE 4-target heterogeneous MRT + Depth32Float_Stencil8 clear & alias rejection");
    return 0;
}

int main(int argc, char **argv)
{
    if (argc != 3 || (strcmp(argv[1], "--offline") && strcmp(argv[1], "--live") &&
                      strcmp(argv[1], "--offline-iosurface") && strcmp(argv[1], "--accel2"))) {
        fprintf(stderr, "Usage: %s --offline|--offline-iosurface|--live|--accel2 /path/to/NVDMetal\n", argv[0]);
        return 2;
    }
    @autoreleasepool {
        BOOL useAccel2 = !strcmp(argv[1], "--accel2");
        BOOL live = useAccel2 || !strcmp(argv[1], "--live");
        void *bundle = dlopen(argv[2], RTLD_NOW | RTLD_LOCAL);
        REQUIRE(bundle, "FAIL: dlopen: %s\n", dlerror());
        Class cls = NSClassFromString(@"NVDMTLDevice");
        nvd_backend_t *(*create)(void) = dlsym(bundle, "nvd_rmapi_backend_create_live");
        const char *(*lastError)(void) = dlsym(bundle, "nvd_rmapi_backend_last_error");
        void (*stats)(const nvd_backend_t *, nvd_rmapi_stats_t *) = dlsym(bundle, "nvd_rmapi_backend_get_stats");
        size_t (*records)(const nvd_backend_t *, nvd_rmapi_submission_record_t *, size_t) =
            dlsym(bundle, "nvd_rmapi_backend_get_submissions");
        REQUIRE(cls && create && lastError && stats && records, "FAIL: entry points missing\n");
        id<NVDRenderProbeDevice> device;
        if (useAccel2) {
            io_service_t service = IOServiceGetMatchingService(kIOMainPortDefault,
                IOServiceMatching("NVDAccel2"));
            REQUIRE(service != IO_OBJECT_NULL, "FAIL: NVDAccel2 service unavailable\n");
            device = [[cls alloc] initWithAcceleratorPort:service];
            IOObjectRelease(service);
        } else {
            device = live ? [[cls alloc] initWithBackend:create() ownsBackend:YES] :
                [(id)cls newOfflineRmapiDevice];
        }
        REQUIRE(device, "FAIL: device: %s\n", lastError());
        id<MTLCommandQueue> queue = [device newCommandQueue];
        REQUIRE(queue, "FAIL: queue: %s\n", lastError());
        enum { width = 37, height = 19, pitch = 256, guard = 256, span = pitch * height, bytes = span + 2 * guard };
        for (unsigned format = 0; format < 2; format++) {
            id<MTLBuffer> buffer = [device newBufferWithLength:bytes options:MTLResourceStorageModeShared];
            REQUIRE(buffer.contents, "FAIL: buffer\n");
            memset(buffer.contents, 0xa5, bytes);
            MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:
                format ? MTLPixelFormatBGRA8Unorm : MTLPixelFormatRGBA8Unorm width:width height:height mipmapped:NO];
            d.usage = MTLTextureUsageRenderTarget;
            d.storageMode = MTLStorageModeShared;
            REQUIRE(![buffer newTextureWithDescriptor:d offset:1 bytesPerRow:pitch], "FAIL: unaligned alias accepted\n");
            REQUIRE(![buffer newTextureWithDescriptor:d offset:guard bytesPerRow:width * 4], "FAIL: unaligned pitch accepted\n");
            REQUIRE(![buffer newTextureWithDescriptor:d offset:span bytesPerRow:pitch], "FAIL: out of bounds alias accepted\n");
            id<MTLTexture> texture = [buffer newTextureWithDescriptor:d offset:guard bytesPerRow:pitch];
            REQUIRE(texture && texture.buffer == buffer && texture.bufferOffset == guard && texture.bufferBytesPerRow == pitch,
                    "FAIL: linear texture alias metadata\n");
            MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
            pass.colorAttachments[0].texture = texture;
            pass.colorAttachments[0].loadAction = MTLLoadActionClear;
            pass.colorAttachments[0].storeAction = MTLStoreActionStore;
            pass.colorAttachments[0].clearColor = MTLClearColorMake(1, 0, 0.5, 1);

            // Reject draw requests atomically: even the preceding clear must
            // not be submitted when the batch contains an unsupported draw.
            id<MTLCommandBuffer> invalid = [queue commandBuffer];
            id<MTLRenderCommandEncoder> reject = [invalid renderCommandEncoderWithDescriptor:pass];
            REQUIRE(reject, "FAIL: clear encoder creation\n");
            [reject drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
            [reject endEncoding]; [invalid commit]; [invalid waitUntilCompleted];
            REQUIRE(invalid.status == MTLCommandBufferStatusError, "FAIL: unsupported draw was accepted\n");
            for (unsigned i = 0; i < bytes; i++) REQUIRE(((uint8_t *)buffer.contents)[i] == 0xa5, "FAIL: rejected batch changed byte %u\n", i);

            id<MTLCommandBuffer> command = [queue commandBuffer];
            id<MTLRenderCommandEncoder> encoder = [command renderCommandEncoderWithDescriptor:pass];
            REQUIRE(encoder, "FAIL: render encoder\n");
            [encoder endEncoding]; [command commit]; [command waitUntilCompleted];
            REQUIRE(command.status == MTLCommandBufferStatusCompleted, "FAIL: render command: %s / %s\n",
                command.error.localizedDescription.UTF8String ?: "unknown", lastError());
            const uint8_t rgba[4] = {format ? 128 : 255, 0, format ? 255 : 128, 255};
            uint8_t pixels[width * height * 4];
            [texture getBytes:pixels bytesPerRow:width * 4 fromRegion:MTLRegionMake2D(0, 0, width, height) mipmapLevel:0];
            for (unsigned i = 0; i < width * height; i++) {
                // 0.5 is between UNORM8 codes 127 and 128. TU106's clear
                // conversion measured 127; the CPU mock rounds to 128.
                for (unsigned k = 0; k < 4; k++) {
                    uint8_t value = pixels[i * 4 + k];
                    BOOL correct = (k == (format ? 0 : 2)) ? (value == 127 || value == 128) : value == rgba[k];
                    REQUIRE(correct, "FAIL: format=%u pixel=%u got=%02x,%02x,%02x,%02x\n", format, i, pixels[i*4], pixels[i*4+1], pixels[i*4+2], pixels[i*4+3]);
                }
            }
            for (unsigned i = 0; i < bytes; i++) {
                BOOL active = i >= guard && i < guard + span && ((i - guard) % pitch) < width * 4;
                if (!active) REQUIRE(((uint8_t *)buffer.contents)[i] == 0xa5, "FAIL: clear damaged padding/guard at %u\n", i);
            }
        }
        nvd_rmapi_stats_t state; stats(device.backend, &state);
        REQUIRE(state.submissions == 2 && state.completed_submissions == 2 && !state.completion_timeouts, "FAIL: submission/completion counters\n");
        nvd_rmapi_submission_record_t *stream = calloc(2, sizeof(*stream));
        REQUIRE(stream && records(device.backend, stream, 2) == 2, "FAIL: command stream records\n");
        for (unsigned record = 0; record < 2; record++) {
            BOOL sawTarget = NO, sawColor = NO, sawRect = NO, sawClear = NO, sawEnable = NO, sawClip = NO;
            const uint32_t *words = stream[record].pb_dwords;
            for (size_t at = 0; at < stream[record].pb_dword_count;) {
                uint32_t hdr = words[at++], op = hdr >> 29, sub = (hdr >> 13) & 7;
                uint32_t count = (hdr >> 16) & 0x1fff, method = (hdr & 0x1fff) * 4;
                REQUIRE(op == 1 && at + count <= stream[record].pb_dword_count, "FAIL: malformed graphics method header\n");
                if (sub == 0 && method == 0x800) {
                    REQUIRE(count == 9 && words[at + 2] == pitch && words[at + 3] == height &&
                        words[at + 4] == (record ? 0xcf : 0xd5) && words[at + 5] == 0x1000 && words[at + 6] == 1,
                        "FAIL: target pitch/format/layout (clc597.h)\n");
                    sawTarget = YES;
                }
                if (sub == 0 && method == 0x1558) {
                    REQUIRE(count == 1 && words[at] == 1, "FAIL: rendering not enabled\n"); sawEnable = YES;
                }
                if (sub == 0 && method == 0xff4) {
                    REQUIRE(count == 2 && words[at] == width << 16 && words[at + 1] == height << 16,
                        "FAIL: surface clip bounds\n"); sawClip = YES;
                }
                if (sub == 0 && method == 0xd80) {
                    REQUIRE(count == 4 && words[at] == 0x3f800000 && words[at + 1] == 0 &&
                        words[at + 2] == 0x3f000000 && words[at + 3] == 0x3f800000, "FAIL: clear float bit patterns\n");
                    sawColor = YES;
                }
                if (sub == 0 && method == 0xd6c) {
                    REQUIRE(count == 2 && words[at] == width << 16 && words[at + 1] == height << 16,
                        "FAIL: clear bounds\n"); sawRect = YES;
                }
                if (sub == 0 && method == 0x19d0) {
                    REQUIRE(count == 1 && words[at] == 0x3c, "FAIL: clear surface mask\n"); sawClear = YES;
                }
                REQUIRE(!(sub == 0 && (method == 0x260 || method == 0x270)), "FAIL: clear-only stream contains draw\n");
                at += count;
            }
            REQUIRE(sawTarget && sawColor && sawRect && sawClear && sawEnable && sawClip, "FAIL: incomplete C597 pass\n");
        }
        free(stream);
        printf("PASS: %s C597 RGBA/BGRA clear, pixel readback, guards and rejected draws; submissions=2 timeouts=0\n",
            live ? "LIVE GPU" : "OFFLINE encoding/mock");
        if (!live) printf("GPU rendering NOT tested; WindowServer acceleration NOT tested\n");
        if (!live && checkMRTClearAndDepthPass(device, queue))
            return 1;
        if (!strcmp(argv[1], "--offline-iosurface") &&
            (checkIOSurfaceDescriptorMatrix(device, queue, bundle) || checkSurfaceFormats(device, queue, bundle) ||
             checkSurfacePlanes(device, queue)))
            return 1;
        if (live || !strcmp(argv[1], "--offline-iosurface"))
            return checkIOSurface(device, queue, live, bundle);
        return 0;
    }
}
