/* SPDX-License-Identifier: MIT */
#import "nvd_metal_api_tests.h"
#import <IOSurface/IOSurface.h>
#import <CoreImage/CoreImage.h>
#import <IOKit/IOKitLib.h>
#include <stdatomic.h>

NSDictionary *nvdTestResult(NSString *name, NSString *state, NSString *detail, NSData *image)
{
    return @{@"name": name, @"state": state, @"detail": detail, @"image": image ?: [NSData data]};
}

static BOOL complete(id<MTLCommandBuffer> command, NVDBackendError backendError, NSString **error)
{
    [command commit];
    [command waitUntilCompleted];
    if (command.status == MTLCommandBufferStatusCompleted)
        return YES;
    const char *detail = backendError ? backendError() : NULL;
    *error = detail && *detail ? @(detail) : command.error.localizedDescription ?: @"Command buffer did not complete";
    return NO;
}

static BOOL bytesAre(const uint8_t *bytes, NSUInteger length, uint8_t expected)
{
    for (NSUInteger i = 0; i < length; i++)
        if (bytes[i] != expected) return NO;
    return YES;
}

NSDictionary *nvdRunQueueLifetimeTest(id<MTLDevice> device, NVDBackendError backendError)
{
    enum { Iterations = 32, Bytes = 256 };
    id<MTLBuffer> target = [device newBufferWithLength:Bytes options:MTLResourceStorageModeShared];
    if (!target.contents)
        return nvdTestResult(@"Queue lifetime", @"Fail", @"Could not allocate the shared readback buffer.", nil);
    for (unsigned i = 0; i < Iterations; i++) {
        __weak id<MTLCommandQueue> retiredQueue;
        @autoreleasepool {
            id<MTLCommandQueue> queue = [device newCommandQueue];
            retiredQueue = queue;
            id<MTLCommandBuffer> command = [queue commandBuffer];
            id<MTLBlitCommandEncoder> encoder = [command blitCommandEncoder];
            if (!queue || !command || !encoder) {
                const char *error = backendError ? backendError() : NULL;
                NSString *reason = error && *error ? @(error) : @"Queue or blit encoder creation failed";
                return nvdTestResult(@"Queue lifetime", @"Fail",
                    [NSString stringWithFormat:@"Iteration %u/%u: %@", i + 1, Iterations, reason], nil);
            }
            [encoder fillBuffer:target range:NSMakeRange(0, Bytes) value:(uint8_t)(i + 1)];
            [encoder endEncoding];
            NSString *error = nil;
            if (!complete(command, backendError, &error) || !bytesAre(target.contents, Bytes, (uint8_t)(i + 1)))
                return nvdTestResult(@"Queue lifetime", @"Fail",
                    [NSString stringWithFormat:@"Iteration %u/%u: %@", i + 1, Iterations,
                        error ?: @"Buffer fill readback did not match"], nil);
            // Explicitly release strong references before draining the pool.
            // This distinguishes a retained Objective-C queue from kernel DMA
            // exhaustion while reusing one Metal device throughout the test.
            encoder = nil;
            command = nil;
            queue = nil;
        }
        if (retiredQueue)
            return nvdTestResult(@"Queue lifetime", @"Fail",
                [NSString stringWithFormat:@"Iteration %u/%u: completed queue is still retained", i + 1, Iterations], nil);
    }
    return nvdTestResult(@"Queue lifetime", @"Pass",
        [NSString stringWithFormat:@"%u queues created and released on one device. All buffer fills matched.", Iterations], nil);
}

static BOOL testBlit(id<MTLDevice> device, id<MTLCommandQueue> queue,
                     NVDBackendError backendError, NSString **detail)
{
    enum { Size = 1024, SrcOffset = 16, DstOffset = 80, CopySize = 512, FillOffset = 640, FillSize = 192 };
    uint8_t source[Size];
    for (NSUInteger i = 0; i < Size; i++)
        source[i] = (uint8_t)((i * 47) ^ (i >> 3));
    id<MTLBuffer> src = [device newBufferWithBytes:source length:Size options:MTLResourceStorageModeShared];
    id<MTLBuffer> dst = [device newBufferWithLength:Size options:MTLResourceStorageModeShared];
    id<MTLCommandBuffer> command = [queue commandBuffer];
    id<MTLBlitCommandEncoder> encoder = [command blitCommandEncoder];
    if (!src || !dst.contents || !encoder) {
        *detail = @"Could not allocate buffers or open the blit encoder";
        return NO;
    }
    memset(dst.contents, 0xa5, Size);
    [dst didModifyRange:NSMakeRange(0, Size)];
    [encoder copyFromBuffer:src sourceOffset:SrcOffset toBuffer:dst destinationOffset:DstOffset size:CopySize];
    [encoder fillBuffer:dst range:NSMakeRange(FillOffset, FillSize) value:0x39];
    [encoder endEncoding];
    __block atomic_uint completed = 0;
    [command addCompletedHandler:^(id<MTLCommandBuffer> buffer) {
        if (buffer.status == MTLCommandBufferStatusCompleted)
            atomic_fetch_add_explicit(&completed, 1, memory_order_relaxed);
    }];
    if (!complete(command, backendError, detail)) return NO;

    uint8_t expected[Size];
    memset(expected, 0xa5, Size);
    memcpy(expected + DstOffset, source + SrcOffset, CopySize);
    memset(expected + FillOffset, 0x39, FillSize);
    if (memcmp(dst.contents, expected, Size) || atomic_load_explicit(&completed, memory_order_relaxed) != 1) {
        *detail = @"Copied bytes, fill, guards, or completion handler did not match";
        return NO;
    }
    *detail = @"512 copied bytes, 192 filled bytes, untouched ranges and one completion callback verified.";
    return YES;
}

static BOOL testCompute(id<MTLDevice> device, id<MTLCommandQueue> queue,
                        NVDBackendError backendError, NSString **detail)
{
    NSError *error = nil;
    id<MTLLibrary> library = [device newLibraryWithSource:
        @"#include <metal_stdlib>\nusing namespace metal;\n"
         "kernel void add(device const float *a [[buffer(0)]], device const float *b [[buffer(1)]], "
         "device float *dst [[buffer(2)]], uint i [[thread_position_in_grid]]) { dst[i] = a[i] + b[i]; }"
        options:nil error:&error];
    id<MTLFunction> function = [library newFunctionWithName:@"add"];
    id<MTLComputePipelineState> pipeline = function ? [device newComputePipelineStateWithFunction:function error:&error] : nil;
    if (!pipeline) {
        *detail = error.localizedDescription ?: @"Could not create the compute pipeline";
        return NO;
    }

    enum { Elements = 256, Threads = 64, Bytes = Elements * sizeof(float) };
    float a[Elements], b[Elements];
    for (unsigned i = 0; i < Elements; i++) {
        a[i] = (float)i * 0.5f;
        b[i] = 1000.0f - (float)i * 0.25f;
    }
    id<MTLBuffer> inputs[] = {
        [device newBufferWithBytes:a length:Bytes options:MTLResourceStorageModeShared],
        [device newBufferWithBytes:b length:Bytes options:MTLResourceStorageModeShared],
    };
    id<MTLBuffer> dst = [device newBufferWithLength:Bytes + Guard * 2 options:MTLResourceStorageModeShared];
    if (!inputs[0] || !inputs[1] || !dst.contents || !queue) {
        *detail = @"Could not allocate compute buffers or queue";
        return NO;
    }
    memset(dst.contents, 0xa5, dst.length);
    [dst didModifyRange:NSMakeRange(0, dst.length)];
    // Check both public dispatch variants with separate halves of the data.
    for (NSUInteger half = 0; half < 2; half++) {
        id<MTLCommandBuffer> command = [queue commandBuffer];
        id<MTLComputeCommandEncoder> encoder = [command computeCommandEncoder];
        if (!encoder) {
            *detail = @"Could not open the compute encoder";
            return NO;
        }
        const NSUInteger offset = half * Bytes / 2;
        [encoder setComputePipelineState:pipeline];
        [encoder setBuffer:inputs[0] offset:offset atIndex:0];
        [encoder setBuffer:inputs[1] offset:offset atIndex:1];
        [encoder setBuffer:dst offset:offset + Guard atIndex:2];
        if (half == 0)
            [encoder dispatchThreadgroups:MTLSizeMake(2,1,1) threadsPerThreadgroup:MTLSizeMake(Threads,1,1)];
        else
            [encoder dispatchThreads:MTLSizeMake(Elements / 2,1,1) threadsPerThreadgroup:MTLSizeMake(Threads,1,1)];
        [encoder endEncoding];
        if (!complete(command, backendError, detail)) return NO;
    }
    const uint8_t *bytes = dst.contents;
    const float *values = (const float *)(bytes + Guard);
    for (unsigned i = 0; i < Elements; i++) {
        if (values[i] != a[i] + b[i]) {
            *detail = [NSString stringWithFormat:@"GPU sum[%u] was %g, expected %g", i, values[i], a[i] + b[i]];
            return NO;
        }
    }
    if (!bytesAre(bytes, Guard, 0xa5) || !bytesAre(bytes + Guard + Bytes, Guard, 0xa5)) {
        *detail = @"Compute wrote outside the result range";
        return NO;
    }
    *detail = @"256 exact GPU sums via dispatchThreadgroups and dispatchThreads. Buffer guards intact.";
    return YES;
}

static MTLRenderPipelineDescriptor *alphaPipelineDescriptor(id<MTLDevice> device, NSString **detail)
{
    NSError *error = nil;
    id<MTLLibrary> library = [device newLibraryWithSource:
        @"#include <metal_stdlib>\nusing namespace metal;\n"
         "vertex float4 alpha_position(uint i [[vertex_id]], device const float4 *p [[buffer(0)]]) { return p[i]; }\n"
         "fragment float4 alpha_color(constant float4 *color [[buffer(0)]]) { return color[0]; }"
        options:nil error:&error];
    MTLRenderPipelineDescriptor *descriptor = [MTLRenderPipelineDescriptor new];
    descriptor.vertexFunction = [library newFunctionWithName:@"alpha_position"];
    descriptor.fragmentFunction = [library newFunctionWithName:@"alpha_color"];
    if (!descriptor.vertexFunction || !descriptor.fragmentFunction) {
        *detail = error.localizedDescription ?: @"Could not compile the alpha shaders";
        return nil;
    }
    MTLRenderPipelineColorAttachmentDescriptor *color = descriptor.colorAttachments[0];
    color.pixelFormat = MTLPixelFormatRGBA8Unorm;
    color.blendingEnabled = YES;
    color.sourceRGBBlendFactor = MTLBlendFactorOne;
    color.sourceAlphaBlendFactor = MTLBlendFactorOne;
    color.destinationRGBBlendFactor = MTLBlendFactorOneMinusSourceAlpha;
    color.destinationAlphaBlendFactor = MTLBlendFactorOneMinusSourceAlpha;
    return descriptor;
}

static id<MTLTexture> newSurfaceTarget(id<MTLDevice> device, MTLTextureDescriptor *descriptor)
{
    NSDictionary *props = @{
        (__bridge NSString *)kIOSurfaceWidth: @(Width),
        (__bridge NSString *)kIOSurfaceHeight: @(Height),
        (__bridge NSString *)kIOSurfaceBytesPerElement: @4,
        (__bridge NSString *)kIOSurfaceBytesPerRow: @(Pitch),
        (__bridge NSString *)kIOSurfacePixelFormat: @((uint32_t)'RGBA'),
    };
    IOSurfaceRef surface = IOSurfaceCreate((__bridge CFDictionaryRef)props);
    if (!surface) return nil;
    id<MTLTexture> texture = [device newTextureWithDescriptor:descriptor iosurface:surface plane:0];
    CFRelease(surface);
    return texture;
}

static BOOL colorNear(const uint8_t *pixel, int r, int g, int b, int a)
{
    return abs(pixel[0] - r) <= 1 && abs(pixel[1] - g) <= 1 &&
           abs(pixel[2] - b) <= 1 && abs(pixel[3] - a) <= 1;
}

static BOOL testAlpha(id<MTLDevice> device, id<MTLCommandQueue> queue, id<MTLRenderPipelineState> pipeline,
                      NVDBackendError backendError, BOOL surfaceBacked, NSString **detail, NSData **image)
{
    MTLTextureDescriptor *desc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
                                                                                 width:Width height:Height mipmapped:NO];
    desc.storageMode = MTLStorageModeShared;
    desc.usage = MTLTextureUsageRenderTarget;
    id<MTLBuffer> backing = surfaceBacked ? nil :
        [device newBufferWithLength:Guard * 2 + Pitch * Height options:MTLResourceStorageModeShared];
    id<MTLTexture> target = surfaceBacked ? newSurfaceTarget(device, desc) :
        [backing newTextureWithDescriptor:desc offset:Guard bytesPerRow:Pitch];
    const float vertices[][4] = {
        {-.75f,-.75f,0,1}, {.75f,-.75f,0,1}, {0,.75f,0,1},
        {-.52f,-.4f,0,1}, {.52f,-.4f,0,1}, {0,.35f,0,1},
    };
    const float colors[][4] = {{0.5f,0,0,0.5f}, {0,0,0.5f,0.5f}};
    id<MTLBuffer> positions = [device newBufferWithBytes:vertices length:sizeof(vertices)
                                                options:MTLResourceStorageModeShared];
    id<MTLBuffer> color = [device newBufferWithBytes:colors length:sizeof(colors)
                                            options:MTLResourceStorageModeShared];
    if (!target || !positions || !color || !queue || (surfaceBacked && !target.iosurface)) {
        *detail = @"Could not allocate the alpha render target, buffers or queue";
        return NO;
    }
    MTLDepthStencilDescriptor *depthDescriptor = [MTLDepthStencilDescriptor new];
    depthDescriptor.depthCompareFunction = MTLCompareFunctionAlways;
    id<MTLDepthStencilState> colorOnlyState = [device newDepthStencilStateWithDescriptor:depthDescriptor];
    if (!colorOnlyState || colorOnlyState.device != device) {
        *detail = @"Could not create the disabled depth/stencil state for the color pass";
        return NO;
    }
    if (backing) {
        memset(backing.contents, 0xa5, backing.length);
        [backing didModifyRange:NSMakeRange(0, backing.length)];
    }
    MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
    MTLRenderPassColorAttachmentDescriptor *attachment = pass.colorAttachments[0];
    attachment.texture = target;
    attachment.clearColor = MTLClearColorMake(0,0,0,0);
    attachment.storeAction = MTLStoreActionStore;
    for (unsigned draw = 0; draw < 2; draw++) {
        attachment.loadAction = draw == 0 ? MTLLoadActionClear : MTLLoadActionLoad;
        id<MTLCommandBuffer> command = [queue commandBuffer];
        id<MTLRenderCommandEncoder> encoder = [command renderCommandEncoderWithDescriptor:pass];
        if (!encoder) {
            *detail = @"Could not open the alpha render encoder";
            return NO;
        }
        [encoder setRenderPipelineState:pipeline];
        [encoder setDepthStencilState:colorOnlyState];
        [encoder setVertexBuffer:positions offset:0 atIndex:0];
        [encoder setFragmentBuffer:color offset:draw * sizeof(colors[0]) atIndex:0];
        [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:draw * 3 vertexCount:3];
        [encoder endEncoding];
        if (!complete(command, backendError, detail)) return NO;
        if (draw == 0 && surfaceBacked) {
            // Simulate a separate IOSurface producer updating a cleared pixel.
            // The next load/store must preserve the new value.
            IOSurfaceRef surface = target.iosurface;
            if (IOSurfaceLock(surface, 0, NULL) != kIOReturnSuccess) {
                *detail = @"Could not lock IOSurface for the external update";
                return NO;
            }
            const uint8_t marker[] = {0, 64, 0, 64};
            memcpy(IOSurfaceGetBaseAddress(surface), marker, sizeof(marker));
            if (IOSurfaceUnlock(surface, 0, NULL) != kIOReturnSuccess) {
                *detail = @"Could not unlock IOSurface after the external update";
                return NO;
            }
        }
    }
    NSMutableData *rgba = [NSMutableData dataWithLength:Width * Height * 4];
    memset(rgba.mutableBytes, 0xa5, rgba.length);
    [target getBytes:rgba.mutableBytes bytesPerRow:Width * 4 fromRegion:MTLRegionMake2D(0,0,Width,Height) mipmapLevel:0];
    const uint8_t *pixels = rgba.bytes;
    unsigned transparent = 0, half = 0, overlap = 0;
    for (unsigned i = 0; i < Width * Height; i++) {
        const uint8_t *p = pixels + i * 4;
        if (i == 0 && surfaceBacked && colorNear(p, 0, 64, 0, 64)) continue;
        if (colorNear(p, 0, 0, 0, 0)) transparent++;
        else if (colorNear(p, 128, 0, 0, 128)) half++;
        else if (colorNear(p, 64, 0, 128, 191)) overlap++;
        else {
            *detail = [NSString stringWithFormat:@"Unexpected RGBA at %u,%u (%u %u %u %u)",
                i % Width, i / Width, p[0], p[1], p[2], p[3]];
            return NO;
        }
    }
    const uint8_t *center = pixels + ((Height / 2) * Width + Width / 2) * 4;
    if (transparent < 25000 || half < 5000 || overlap < 3800 || overlap > 4200 ||
        !colorNear(center, 64, 0, 128, 191) || (surfaceBacked && !colorNear(pixels, 0, 64, 0, 64))) {
        *detail = [NSString stringWithFormat:@"Alpha coverage or IOSurface marker differed (%u clear, %u half, %u mixed)",
                  transparent, half, overlap];
        return NO;
    }
    if (backing) {
        const uint8_t *bytes = backing.contents;
        if (!bytesAre(bytes, Guard, 0xa5) || !bytesAre(bytes + backing.length - Guard, Guard, 0xa5)) {
            *detail = @"Alpha rendering changed the target guards";
            return NO;
        }
        for (unsigned y = 0; y < Height; y++) {
            if (!bytesAre(bytes + Guard + y * Pitch + Width * 4, Pitch - Width * 4, 0xa5)) {
                *detail = @"Alpha rendering changed the row padding";
                return NO;
            }
        }
    }
    *image = rgba;
    *detail = surfaceBacked
        ? @"IOSurface load preserved an external pixel update. Store returned the blend and correct alpha."
        : [NSString stringWithFormat:@"%u transparent, %u at 50%% alpha, %u overlap pixels at 75%% alpha. Guards intact.",
            transparent, half, overlap];
    return YES;
}

static BOOL testRenderState(id<MTLDevice> device, id<MTLCommandQueue> queue,
                             MTLRenderPipelineDescriptor *pipelineDescriptor,
                             NVDBackendError backendError, NSString **detail, NSData **image)
{
    MTLRenderPipelineDescriptor *descriptor = [pipelineDescriptor copy];
    descriptor.colorAttachments[0].blendingEnabled = NO;
    NSError *error = nil;
    id<MTLRenderPipelineState> pipeline = [device newRenderPipelineStateWithDescriptor:descriptor error:&error];
    MTLTextureDescriptor *desc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
                                                                                 width:Width height:Height mipmapped:NO];
    desc.usage = MTLTextureUsageRenderTarget;
    desc.storageMode = MTLStorageModePrivate;
    id<MTLTexture> target = [device newTextureWithDescriptor:desc];
    const float vertices[][4] = {{-1,-1,0,1}, {3,-1,0,1}, {-1,3,0,1}};
    const float colors[][4] = {{1,0,0,1}, {0,1,0,1}};
    id<MTLBuffer> positions = [device newBufferWithBytes:vertices length:sizeof(vertices)
                                                options:MTLResourceStorageModeShared];
    id<MTLBuffer> color = [device newBufferWithBytes:colors length:sizeof(colors)
                                            options:MTLResourceStorageModeShared];
    if (!pipeline || !target || target.storageMode != MTLStorageModePrivate || !positions || !color || !queue) {
        *detail = error.localizedDescription ?: @"Could not allocate the device-created render target or pipeline";
        return NO;
    }
    MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
    MTLRenderPassColorAttachmentDescriptor *attachment = pass.colorAttachments[0];
    attachment.texture = target;
    attachment.loadAction = MTLLoadActionClear;
    attachment.storeAction = MTLStoreActionStore;
    attachment.clearColor = MTLClearColorMake(0,0,1,1);
    const MTLScissorRect rects[] = {{37,23,70,41}, {150,77,53,29}};
    id<MTLCommandBuffer> command = [queue commandBuffer];
    id<MTLRenderCommandEncoder> encoder = [command renderCommandEncoderWithDescriptor:pass];
    if (!encoder) {
        *detail = @"Render encoder rejected the device-created target";
        return NO;
    }
    [encoder setRenderPipelineState:pipeline];
    [encoder setVertexBuffer:positions offset:0 atIndex:0];
    for (unsigned i = 0; i < 2; i++) {
        [encoder setScissorRect:rects[i]];
        [encoder setFragmentBuffer:color offset:i * sizeof(colors[0]) atIndex:0];
        [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    }
    [encoder endEncoding];
    if (!complete(command, backendError, detail)) return NO;

    // A shared target provides public getBytes readback for the same draw
    // state. The private target above verifies submission and storage metadata.
    desc.storageMode = MTLStorageModeShared;
    id<MTLTexture> sharedTarget = [device newTextureWithDescriptor:desc];
    attachment.texture = sharedTarget;
    command = [queue commandBuffer];
    encoder = [command renderCommandEncoderWithDescriptor:pass];
    if (!encoder) {
        *detail = @"Render encoder rejected the shared device-created target";
        return NO;
    }
    [encoder setRenderPipelineState:pipeline];
    [encoder setVertexBuffer:positions offset:0 atIndex:0];
    for (unsigned i = 0; i < 2; i++) {
        [encoder setScissorRect:rects[i]];
        [encoder setFragmentBuffer:color offset:i * sizeof(colors[0]) atIndex:0];
        [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    }
    [encoder endEncoding];
    if (!complete(command, backendError, detail)) return NO;
    NSMutableData *rgba = [NSMutableData dataWithLength:Width * Height * 4];
    [sharedTarget getBytes:rgba.mutableBytes bytesPerRow:Width * 4
               fromRegion:MTLRegionMake2D(0,0,Width,Height) mipmapLevel:0];
    const uint8_t *pixels = rgba.bytes;
    for (unsigned y = 0; y < Height; y++) {
        for (unsigned x = 0; x < Width; x++) {
            BOOL first = x >= rects[0].x && x < rects[0].x + rects[0].width &&
                         y >= rects[0].y && y < rects[0].y + rects[0].height;
            BOOL second = x >= rects[1].x && x < rects[1].x + rects[1].width &&
                          y >= rects[1].y && y < rects[1].y + rects[1].height;
            if (!colorNear(pixels + (y * Width + x) * 4, first ? 255 : 0, second ? 255 : 0,
                           first || second ? 0 : 255, 255)) {
                *detail = [NSString stringWithFormat:@"Scissor readback differed at %u,%u", x, y];
                return NO;
            }
        }
    }
    *image = rgba;
    attachment.loadAction = MTLLoadActionDontCare;
    command = [queue commandBuffer];
    encoder = [command renderCommandEncoderWithDescriptor:pass];
    if (!encoder) {
        *detail = @"Render encoder rejected MTLLoadActionDontCare";
        return NO;
    }
    [encoder setRenderPipelineState:pipeline];
    [encoder setVertexBuffer:positions offset:0 atIndex:0];
    [encoder setFragmentBuffer:color offset:sizeof(colors[0]) atIndex:0];
    [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    [encoder endEncoding];
    if (!complete(command, backendError, detail)) return NO;
    NSMutableData *filled = [NSMutableData dataWithLength:rgba.length];
    [sharedTarget getBytes:filled.mutableBytes bytesPerRow:Width * 4
               fromRegion:MTLRegionMake2D(0,0,Width,Height) mipmapLevel:0];
    pixels = filled.bytes;
    for (unsigned i = 0; i < Width * Height; i++) {
        if (!colorNear(pixels + i * 4, 0,255,0,255)) {
            *detail = @"Full-target overwrite after DontCare load did not cover every pixel";
            return NO;
        }
    }
    attachment.storeAction = MTLStoreActionDontCare;
    command = [queue commandBuffer];
    encoder = [command renderCommandEncoderWithDescriptor:pass];
    if (!encoder) {
        *detail = @"Render encoder rejected MTLStoreActionDontCare";
        return NO;
    }
    [encoder endEncoding];
    if (!complete(command, backendError, detail)) return NO;
    *detail = @"Two independent scissor rectangles and DontCare load overwrite verified in 40,960 pixels. Private target submission and DontCare store accepted.";
    return YES;
}

@protocol NVDDesktopQueueSPI <MTLCommandQueue>
- (BOOL)setBackgroundGPUPriority:(NSUInteger)priority;
- (BOOL)setGPUPriority:(NSUInteger)priority;
- (NSUInteger)getGPUPriority;
- (NSUInteger)getBackgroundGPUPriority;
@end

@protocol NVDDesktopDeviceSPI <MTLDevice>
- (BOOL)supportPriorityBand;
- (io_service_t)acceleratorPort;
- (NSUInteger)sharedMemorySize;
- (NSUInteger)dedicatedMemorySize;
@end

static NSDictionary *testCoreImageContext(id<MTLDevice> device, NVDBackendError backendError)
{
    id<NVDDesktopQueueSPI> queue = (id)[device newCommandQueue];
    if (!queue) {
        const char *error = backendError ? backendError() : NULL;
        return nvdTestResult(@"CoreImage context", @"Fail", error && *error ? @(error) : @"Could not create a queue.", nil);
    }
    const SEL requiredQueue[] = {
        @selector(setBackgroundGPUPriority:), @selector(setGPUPriority:),
        @selector(getGPUPriority), @selector(getBackgroundGPUPriority),
    };
    for (unsigned i = 0; i < sizeof(requiredQueue) / sizeof(requiredQueue[0]); i++) {
        if (![queue respondsToSelector:requiredQueue[i]])
            return nvdTestResult(@"CoreImage context", @"Unsupported",
                [NSString stringWithFormat:@"Queue is missing %@", NSStringFromSelector(requiredQueue[i])], nil);
    }
    if (![device respondsToSelector:@selector(sharedMemorySize)] ||
        ![device respondsToSelector:@selector(dedicatedMemorySize)])
        return nvdTestResult(@"CoreImage context", @"Unsupported", @"Device memory-size queries are unavailable.", nil);

    if (![device respondsToSelector:@selector(supportPriorityBand)] ||
        [(id<NVDDesktopDeviceSPI>)device supportPriorityBand])
        return nvdTestResult(@"CoreImage context", @"Fail",
            @"Compositor priority-band capability is missing or inconsistent with fixed-priority queues.", nil);

    NSUInteger priority = queue.getGPUPriority;
    NSUInteger background = queue.getBackgroundGPUPriority;
    if ([queue setGPUPriority:1] || [queue setBackgroundGPUPriority:1] ||
        queue.getGPUPriority != priority || queue.getBackgroundGPUPriority != background)
        return nvdTestResult(@"CoreImage context", @"Fail", @"Fixed-priority queue accepted an unsupported change.", nil);
    if ([(id<NVDDesktopDeviceSPI>)device sharedMemorySize] != NSProcessInfo.processInfo.physicalMemory ||
        ![(id<NVDDesktopDeviceSPI>)device dedicatedMemorySize])
        return nvdTestResult(@"CoreImage context", @"Fail", @"Device memory-size metadata was invalid.", nil);

    io_service_t service = [(id<NVDDesktopDeviceSPI>)device acceleratorPort];
    uint64_t registryID = 0;
    if (!service || IORegistryEntryGetRegistryEntryID(service, &registryID) != KERN_SUCCESS ||
        registryID != device.registryID)
        return nvdTestResult(@"CoreImage context", @"Fail", @"Device accelerator service and registry identity did not match.", nil);

    CIContext *context = [CIContext contextWithMTLDevice:device options:@{kCIContextUseSoftwareRenderer: @NO}];
    return nvdTestResult(@"CoreImage context", context ? @"Pass" : @"Fail",
        context ? @"Metal context initialized. Fixed-priority queue and memory queries verified. Image rendering remains unverified."
                : @"CoreImage returned no Metal context.", nil);
}

static NSDictionary *probePipeline(id<MTLDevice> device, MTLRenderPipelineDescriptor *descriptor, NSString *name)
{
    NSError *error = nil;
    id<MTLRenderPipelineState> state = [device newRenderPipelineStateWithDescriptor:descriptor error:&error];
    if (!state && error)
        return nvdTestResult(name, @"Unsupported", error.localizedDescription, nil);
    return nvdTestResult(name, @"Unverified", state ? @"Pipeline accepted. This suite has no pixel test for it."
                                                   : @"Pipeline returned nil without an error.", nil);
}

NSArray<NSDictionary *> *nvdRunAdditionalTests(id<MTLDevice> device, NVDBackendError backendError)
{
    NSMutableArray *results = [NSMutableArray array];
    id<MTLCommandQueue> queue = [device newCommandQueue];
    NSString *detail = nil;
    MTLRenderPipelineDescriptor *descriptor = alphaPipelineDescriptor(device, &detail);
    NSError *error = nil;
    id<MTLRenderPipelineState> pipeline = descriptor ? [device newRenderPipelineStateWithDescriptor:descriptor error:&error] : nil;
    for (unsigned i = 0; i < 2; i++) {
        @autoreleasepool {
            NSData *image = nil;
            detail = pipeline ? nil : error.localizedDescription ?: detail;
            BOOL passed = pipeline && testAlpha(device, queue, pipeline, backendError, i == 1, &detail, &image);
            [results addObject:nvdTestResult(i == 0 ? @"Alpha blending" : @"IOSurface load/store",
                                            passed ? @"Pass" : @"Fail", detail, image)];
        }
    }
    @autoreleasepool {
        NSData *image = nil;
        BOOL passed = descriptor && testRenderState(device, queue, descriptor, backendError, &detail, &image);
        [results addObject:nvdTestResult(@"Render target and scissor", passed ? @"Pass" : @"Fail", detail, image)];
    }
    @autoreleasepool {
        BOOL copied = testBlit(device, queue, backendError, &detail);
        [results addObject:nvdTestResult(@"Buffer copy and fill", copied ? @"Pass" : @"Fail", detail, nil)];
    }
    @autoreleasepool {
        BOOL summed = testCompute(device, queue, backendError, &detail);
        [results addObject:nvdTestResult(@"Compute dispatch", summed ? @"Pass" : @"Fail", detail, nil)];
    }

    if (pipeline) {
        MTLRenderPipelineDescriptor *depth = [descriptor copy];
        depth.depthAttachmentPixelFormat = MTLPixelFormatDepth32Float;
        [results addObject:probePipeline(device, depth, @"Depth attachment")];
        MTLRenderPipelineDescriptor *msaa = [descriptor copy];
        msaa.rasterSampleCount = 4;
        [results addObject:probePipeline(device, msaa, @"4× MSAA")];
        MTLRenderPipelineDescriptor *mrt = [descriptor copy];
        mrt.colorAttachments[1].pixelFormat = MTLPixelFormatRGBA8Unorm;
        [results addObject:probePipeline(device, mrt, @"Multiple color targets")];
    }
    @autoreleasepool {
        [results addObject:testCoreImageContext(device, backendError)];
    }
    return results;
}
