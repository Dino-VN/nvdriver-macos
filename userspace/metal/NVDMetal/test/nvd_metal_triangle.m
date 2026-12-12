/* SPDX-License-Identifier: MIT
 * The offline mode validates encoding only; live checks actual rasterization.
 */
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <dlfcn.h>
#include <stdio.h>
#include <string.h>
#include "nvd_rmapi_backend.h"
#include "nvd_pushbuf.h"
#include "nouveau/headers/nvidia/classes/clc597.h"

@protocol NVDTriangleDevice <MTLDevice>
+ (instancetype)newOfflineRmapiDevice;
- (instancetype)initWithBackend:(nvd_backend_t *)backend ownsBackend:(BOOL)owns;
- (nvd_backend_t *)backend;
@end
#define CHECK(x, ...) do { if (!(x)) { fprintf(stderr, __VA_ARGS__); return 1; } } while(0)

int main(int argc, char **argv) {
    if (argc != 3 || (strcmp(argv[1], "--live") && strcmp(argv[1], "--offline"))) return 2;
    @autoreleasepool {
        BOOL live = !strcmp(argv[1], "--live");
        void *bundle = dlopen(argv[2], RTLD_NOW | RTLD_LOCAL);
        CHECK(bundle, "FAIL: dlopen %s\n", dlerror());
        nvd_backend_t *(*create)(void) = dlsym(bundle, "nvd_rmapi_backend_create_live");
        const char *(*lastError)(void) = dlsym(bundle, "nvd_rmapi_backend_last_error");
        size_t (*records)(const nvd_backend_t *, nvd_rmapi_submission_record_t *, size_t) =
            dlsym(bundle, "nvd_rmapi_backend_get_submissions");
        Class cls = NSClassFromString(@"NVDMTLDevice");
        CHECK(create && lastError && records && cls, "FAIL: entry points\n");
        bool (*testHelper)(void) = dlsym(bundle, "nvd_mme_helper_self_test");
        CHECK(testHelper && testHelper(), "FAIL: helper-invocation MME simulation\n");
        id<NVDTriangleDevice> device = live ? [[cls alloc] initWithBackend:create() ownsBackend:YES] :
            [(id)cls newOfflineRmapiDevice];
        CHECK(device, "FAIL: device %s\n", lastError());
        NSError *error = nil;
        id<MTLLibrary> library = [device newLibraryWithSource:
            @"#include <metal_stdlib>\nusing namespace metal;\n"
             "vertex float4 tri_vertex(uint vid [[vertex_id]], device const float4 *positions [[buffer(0)]]) { return positions[vid]; }\n"
             "fragment float4 tri_fragment(constant float4 *color [[buffer(0)]]) { return color[0]; }\n"
             options:nil error:&error];
        CHECK(library, "FAIL: MSL %s\n", error.localizedDescription.UTF8String);
        MTLRenderPipelineDescriptor *pipelineDesc = [MTLRenderPipelineDescriptor new];
        pipelineDesc.vertexFunction = [library newFunctionWithName:@"tri_vertex"];
        pipelineDesc.fragmentFunction = [library newFunctionWithName:@"tri_fragment"];
        CHECK(pipelineDesc.vertexFunction && pipelineDesc.fragmentFunction,
            "FAIL: graphics function lookup names=%s vertex=%p fragment=%p\n", library.functionNames.description.UTF8String,
            pipelineDesc.vertexFunction, pipelineDesc.fragmentFunction);
        printf("Stages: vertex=%lu fragment=%lu device=%p vs-device=%p fs-device=%p\n",
            (unsigned long)pipelineDesc.vertexFunction.functionType, (unsigned long)pipelineDesc.fragmentFunction.functionType,
            device, pipelineDesc.vertexFunction.device, pipelineDesc.fragmentFunction.device);
        pipelineDesc.colorAttachments[0].pixelFormat = MTLPixelFormatRGBA8Unorm;
        id<MTLRenderPipelineState> pipeline = [device newRenderPipelineStateWithDescriptor:pipelineDesc error:&error];
        CHECK(pipeline, "FAIL: pipeline %s\n", error.localizedDescription.UTF8String);
        const float vertices[6][4] = {{-.75f,-.75f,0,1},{.75f,-.75f,0,1},{0,.75f,0,1},
            {-.25f,-.25f,0,1},{.25f,-.25f,0,1},{0,.25f,0,1}};
        const float colors[][4] = {{1,0,0,1},{0,1,0,1},{0.5f,0,0,0.5f}};
        id<MTLBuffer> positions = [device newBufferWithBytes:vertices length:sizeof(vertices) options:MTLResourceStorageModeShared];
        id<MTLBuffer> colorBuffer = [device newBufferWithBytes:colors length:sizeof(colors) options:MTLResourceStorageModeShared];
        enum { W = 64, H = 64, P = 256, G = 256, SIZE = P * H + G * 2 };
        id<MTLBuffer> pixels = [device newBufferWithLength:SIZE options:MTLResourceStorageModeShared];
        CHECK(positions && colorBuffer && pixels.contents, "FAIL: buffers\n"); memset(pixels.contents, 0xa5, SIZE);
        MTLTextureDescriptor *textureDesc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
            width:W height:H mipmapped:NO];
        textureDesc.usage = MTLTextureUsageRenderTarget; textureDesc.storageMode = MTLStorageModeShared;
        id<MTLTexture> texture = [pixels newTextureWithDescriptor:textureDesc offset:G bytesPerRow:P];
        CHECK(texture, "FAIL: target\n");
        MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
        pass.colorAttachments[0].texture = texture;
        pass.colorAttachments[0].loadAction = MTLLoadActionClear;
        pass.colorAttachments[0].storeAction = MTLStoreActionStore;
        pass.colorAttachments[0].clearColor = MTLClearColorMake(0,0,1,1);
        id<MTLCommandQueue> queue = [device newCommandQueue]; CHECK(queue, "FAIL: queue %s\n", lastError());
        id<MTLCommandBuffer> command = [queue commandBuffer];
        id<MTLRenderCommandEncoder> encoder = [command renderCommandEncoderWithDescriptor:pass];
        CHECK(encoder, "FAIL: encoder\n");
        [encoder setRenderPipelineState:pipeline];
        [encoder setVertexBuffer:positions offset:0 atIndex:0];
        [encoder setFragmentBuffer:colorBuffer offset:0 atIndex:0];
        [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
        [encoder endEncoding]; [command commit]; [command waitUntilCompleted];
        CHECK(command.status == MTLCommandBufferStatusCompleted, "FAIL: submission %s / %s\n", command.error.localizedDescription.UTF8String, lastError());
        nvd_rmapi_submission_record_t *record = calloc(1, sizeof(*record));
        CHECK(record && records(device.backend, record, 1) == 1, "FAIL: record\n");
        BOOL vertexStage = NO, fragmentStage = NO, draw = NO;
        BOOL sphVersion = NO, aamVersion = NO, separateTopology = NO, triangleTopology = NO;
        for (size_t i = 0; i < record->pb_dword_count;) {
            uint32_t hdr = record->pb_dwords[i++], count = (hdr >> 16) & 0x1fff;
            uint32_t method = (hdr & 0x1fff) * 4, sub = (hdr >> 13) & 7;
            uint32_t op = hdr >> 29;
            CHECK((op == NVD_PB_OP_INC || op == NVD_PB_OP_ONE_INC) && count &&
                i + count <= record->pb_dword_count, "FAIL: malformed header\n");
            // Decode public Mesa class definitions, including state required
            // before draw launch rather than only the final vertex count.
            for (uint32_t word = 0; sub == 0 && word < count; word++) {
                uint32_t address = method + 4 * (op == NVD_PB_OP_INC ? word : (word != 0));
                uint32_t value = record->pb_dwords[i + word];
                CHECK(address != NVC597_SET_ANTI_ALIAS_RASTER,
                    "FAIL: stream contains SET_ANTI_ALIAS_RASTER, which stalls TU106\n");
                if (address == NVC597_SET_PIPELINE_SHADER(1) && value == 0x11) vertexStage = YES;
                if (address == NVC597_SET_PIPELINE_SHADER(5) && value == 0x51) fragmentStage = YES;
                if (address == NVC597_CHECK_SPH_VERSION && value == 0x30003) sphVersion = YES;
                if (address == NVC597_CHECK_AAM_VERSION && value == 0x20002) aamVersion = YES;
                if (address == NVC597_SET_PRIMITIVE_TOPOLOGY_CONTROL && value ==
                    NVC597_SET_PRIMITIVE_TOPOLOGY_CONTROL_OVERRIDE_USE_SEPARATE_TOPOLOGY_STATE) separateTopology = YES;
                if (address == NVC597_SET_PRIMITIVE_TOPOLOGY && value ==
                    NVC597_SET_PRIMITIVE_TOPOLOGY_V_TRIANGLELIST) triangleTopology = YES;
                if (address == NVC597_DRAW_VERTEX_ARRAY_BEGIN_END_B && value == 3) {
                    CHECK(vertexStage && fragmentStage && sphVersion && aamVersion && separateTopology && triangleTopology,
                        "FAIL: draw launched without required shader/topology state\n");
                    draw = YES;
                }
            }
            i += count;
        }
        free(record); CHECK(vertexStage && fragmentStage && draw, "FAIL: missing stage/draw methods\n");
        const uint8_t *data = pixels.contents;
        for (unsigned i = 0; i < G; i++) CHECK(data[i] == 0xa5 && data[G + P*H + i] == 0xa5, "FAIL: target guard\n");
        if (live) {
            unsigned red = 0, blue = 0;
            for (unsigned y = 0; y < H; y++) for (unsigned x = 0; x < W; x++) {
                const uint8_t *p = data + G + y * P + x * 4;
                if (p[0] == 255 && p[1] == 0 && p[2] == 0 && p[3] == 255) red++;
                else if (p[0] == 0 && p[1] == 0 && p[2] == 255 && p[3] == 255) blue++;
                else { fprintf(stderr, "FAIL: unexpected pixel (%u,%u)=%02x,%02x,%02x,%02x\n",x,y,p[0],p[1],p[2],p[3]); return 1; }
            }
            const uint8_t *center = data + G + 32 * P + 32 * 4;
            CHECK(center[0] == 255 && center[2] == 0 && red > 1000 && red < 1300 && red + blue == W*H,
                "FAIL: triangle rasterization center=%02x,%02x,%02x,%02x red=%u blue=%u\n",center[0],center[1],center[2],center[3],red,blue);
            printf("PASS: LIVE GPU vertex/fragment triangle: red=%u background=%u, guards intact\n", red, blue);
        } else puts("PASS: triangle shaders and C597 command encoding; GPU rasterization NOT tested");

        // Two draws must snapshot their own VS/FS CB0 descriptors. The inner
        // green triangle also exercises a nonzero vertexStart and buffer offset.
        command = [queue commandBuffer];
        encoder = [command renderCommandEncoderWithDescriptor:pass];
        CHECK(encoder, "FAIL: second encoder\n");
        [encoder setRenderPipelineState:pipeline];
        [encoder setVertexBuffer:positions offset:0 atIndex:0];
        [encoder setFragmentBuffer:colorBuffer offset:0 atIndex:0];
        [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
        [encoder setFragmentBuffer:colorBuffer offset:sizeof(colors[0]) atIndex:0];
        [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:3 vertexCount:3];
        [encoder endEncoding]; [command commit]; [command waitUntilCompleted];
        CHECK(command.status == MTLCommandBufferStatusCompleted, "FAIL: two draws %s / %s\n",
            command.error.localizedDescription.UTF8String, lastError());
        for (unsigned i = 0; i < G; i++) CHECK(data[i] == 0xa5 && data[G + P*H + i] == 0xa5,
            "FAIL: two-draw target guard\n");
        if (live) {
            unsigned red = 0, green = 0, blue = 0;
            for (unsigned y = 0; y < H; y++) for (unsigned x = 0; x < W; x++) {
                const uint8_t *p = data + G + y * P + x * 4;
                if (p[0] == 255 && p[1] == 0 && p[2] == 0 && p[3] == 255) red++;
                else if (p[0] == 0 && p[1] == 255 && p[2] == 0 && p[3] == 255) green++;
                else if (p[0] == 0 && p[1] == 0 && p[2] == 255 && p[3] == 255) blue++;
                else { fprintf(stderr, "FAIL: two-draw pixel (%u,%u)\n", x, y); return 1; }
            }
            CHECK(red == 1024 && green == 128 && blue == 2944,
                "FAIL: two draws red=%u green=%u blue=%u\n", red, green, blue);
            printf("PASS: LIVE GPU two draws, independent VS/FS bindings and vertexStart: red=%u green=%u blue=%u\n",
                red, green, blue);
        } else puts("PASS: two draws encoded in one submission; GPU rasterization NOT tested");

        MTLRenderPipelineColorAttachmentDescriptor *blend = pipelineDesc.colorAttachments[0];
        blend.blendingEnabled = YES;
        blend.rgbBlendOperation = MTLBlendOperationAdd;
        blend.alphaBlendOperation = MTLBlendOperationAdd;
        blend.sourceRGBBlendFactor = MTLBlendFactorOne;
        blend.sourceAlphaBlendFactor = MTLBlendFactorOne;
        blend.destinationRGBBlendFactor = MTLBlendFactorOneMinusSourceAlpha;
        blend.destinationAlphaBlendFactor = MTLBlendFactorOneMinusSourceAlpha;
        id<MTLRenderPipelineState> blendPipeline = [device newRenderPipelineStateWithDescriptor:pipelineDesc error:&error];
        CHECK(blendPipeline, "FAIL: blend pipeline %s\n", error.localizedDescription.UTF8String);
        blend.destinationAlphaBlendFactor = MTLBlendFactorOne;
        CHECK(![device newRenderPipelineStateWithDescriptor:pipelineDesc error:&error] && error,
            "FAIL: unsupported alpha equation accepted\n");

        pass.colorAttachments[0].clearColor = MTLClearColorMake(0,0,0.5,0.5);
        command = [queue commandBuffer];
        encoder = [command renderCommandEncoderWithDescriptor:pass];
        CHECK(encoder, "FAIL: blend encoder\n");
        [encoder setRenderPipelineState:blendPipeline];
        [encoder setVertexBuffer:positions offset:0 atIndex:0];
        [encoder setFragmentBuffer:colorBuffer offset:2 * sizeof(colors[0]) atIndex:0];
        [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
        [encoder endEncoding]; [command commit]; [command waitUntilCompleted];
        CHECK(command.status == MTLCommandBufferStatusCompleted, "FAIL: blend submission %s / %s\n",
            command.error.localizedDescription.UTF8String, lastError());
        for (unsigned i = 0; i < G; i++) CHECK(data[i] == 0xa5 && data[G + P*H + i] == 0xa5,
            "FAIL: blend target guard\n");
        if (live) {
            unsigned composited = 0, background = 0;
            for (unsigned y = 0; y < H; y++) for (unsigned x = 0; x < W; x++) {
                const uint8_t *p = data + G + y * P + x * 4;
                if (p[0] >= 127 && p[0] <= 128 && p[1] == 0 && p[2] >= 63 && p[2] <= 64 &&
                    p[3] >= 190 && p[3] <= 192) composited++;
                else if (p[0] == 0 && p[1] == 0 && p[2] >= 127 && p[2] <= 128 && p[3] == p[2]) background++;
                else { fprintf(stderr, "FAIL: blend pixel (%u,%u)=%u,%u,%u,%u\n", x, y, p[0], p[1], p[2], p[3]); return 1; }
            }
            CHECK(composited == 1152 && background == 2944,
                "FAIL: blend coverage composited=%u background=%u\n", composited, background);
            printf("PASS: LIVE GPU premultiplied source-over, %u composited and %u background pixels\n", composited, background);
        } else puts("PASS: source-over encoded and unsupported equation rejected");
        if (!live) {
            // Only the offline mock exposes CPU pointers for captured data.
            const void *(*map)(const nvd_backend_t *, uint64_t, size_t) =
                dlsym(bundle, "nvd_rmapi_backend_gpu_va_to_cpu");
            CHECK(map, "FAIL: no address inspector\n");
            command = [queue commandBufferWithUnretainedReferences];
            @autoreleasepool {
                encoder = [command renderCommandEncoderWithDescriptor:pass];
                [encoder setRenderPipelineState:pipeline];
                MTLViewport viewport = {5, 7, 32, 24, 0.75, 0.25};
                [encoder setViewports:&viewport count:1];
                MTLScissorRect rect = {0, 0, W, H};
                [encoder setScissorRects:&rect count:1];
                float temporary[4];
                memcpy(temporary, colors[0], sizeof(temporary));
                [encoder setVertexBytes:vertices length:sizeof(vertices) atIndex:0];
                [encoder setFragmentBytes:temporary length:sizeof(temporary) atIndex:0];
                memset(temporary, 0, sizeof(temporary));
                [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
                [encoder endEncoding];
                encoder = nil;
            }
            [command commit];
            CHECK(command.status == MTLCommandBufferStatusCompleted, "FAIL: inline draw %s\n", lastError());
            nvd_rmapi_submission_record_t *history = calloc(NVD_RMAPI_MAX_SUBMISSIONS, sizeof(*history));
            CHECK(history && records(device.backend, history, 4) == 4, "FAIL: inline record\n");
            uint64_t firstCB = 0;
            for (unsigned n = 0; n <= 3; n += 3) {
                record = &history[n];
                unsigned stages = 0;
                BOOL transformed = NO, clipped = NO;
                for (size_t i = 0; i < record->pb_dword_count;) {
                    uint32_t header = record->pb_dwords[i++], count = (header >> 16) & 0x1fff;
                    uint32_t method = (header & 0x1fff) * 4;
                    CHECK(count && i + count <= record->pb_dword_count, "FAIL: inline packet\n");
                    const uint32_t *words = record->pb_dwords + i;
                    if (((header >> 13) & 7) == 0) {
                        if (method == NVC597_SET_CONSTANT_BUFFER_SELECTOR_A && count == 3) {
                            uint64_t address = ((uint64_t)words[1] << 32) | words[2];
                            if (!firstCB) firstCB = address;
                            if (n) {
                                const uint64_t *binding = map(device.backend, address, sizeof(uint64_t));
                                size_t size = stages ? sizeof(colors[0]) : sizeof(vertices);
                                const void *expected = stages ? (const void *)colors : (const void *)vertices;
                                const void *copy = binding ? map(device.backend, *binding, size) : NULL;
                                CHECK(copy && !memcmp(copy, expected, size), "FAIL: inline copy at stage %u\n", stages);
                            }
                            stages++;
                        }
                        if (method == NVC597_SET_VIEWPORT_SCALE_X(0) && count == 6) {
                            const float sub[] = {16,-12,-0.5,21,19,0.75}, full[] = {32,-32,1,32,32,0};
                            transformed = !memcmp(words, n ? sub : full, sizeof(full));
                        }
                        if (method == NVC597_SET_VIEWPORT_CLIP_HORIZONTAL(0) && count == 4) {
                            const float depth[] = {0.25,0.75}, normal[] = {0,1};
                            clipped = words[0] == (n ? (32 << 16) + 5 : W << 16) &&
                                words[1] == (n ? (24 << 16) + 7 : H << 16) &&
                                !memcmp(words + 2, n ? depth : normal, sizeof(depth));
                        }
                    }
                    i += count;
                }
                CHECK(transformed && clipped && stages == 2, "FAIL: viewport or shader stages\n");
            }
            command = [queue commandBuffer];
            encoder = [command renderCommandEncoderWithDescriptor:pass];
            [encoder setViewport:(MTLViewport){0,0,NAN,H,0,1}];
            [encoder endEncoding]; [command commit];
            CHECK(command.status == MTLCommandBufferStatusError && records(device.backend, NULL, 0) == 4,
                "FAIL: invalid viewport accepted\n");
            puts("PASS: full and offset viewports, reversed Z, rejected NaN and unretained inline bytes");

            // Five prior draws. Each draw consumes two of 1024 CB0 slots
            // (nvd_rmapi_backend.c). Finish the ring, then switch engines.
            for (unsigned remaining = 512 - 5; remaining;) {
                unsigned batch = MIN(remaining, 28U);
                command = [queue commandBuffer];
                encoder = [command renderCommandEncoderWithDescriptor:pass];
                [encoder setRenderPipelineState:pipeline];
                const NSUInteger offsets[] = {0};
                id<MTLBuffer> __unsafe_unretained vs[] = {positions}, fs[] = {colorBuffer};
                [encoder setVertexBuffers:vs offsets:offsets withRange:NSMakeRange(0,1)];
                [encoder setFragmentBuffers:fs offsets:offsets withRange:NSMakeRange(0,1)];
                [encoder setVertexBufferOffset:0 atIndex:0];
                [encoder setFragmentBufferOffset:sizeof(colors[0]) atIndex:0];
                for (unsigned d = 0; d < batch; d++)
                    [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
                [encoder endEncoding]; [command commit];
                CHECK(command.status == MTLCommandBufferStatusCompleted, "FAIL: wrap draw %s\n", lastError());
                remaining -= batch;
            }
            id<MTLLibrary> compute = [device newLibraryWithSource:
                @"#include <metal_stdlib>\nusing namespace metal;\n"
                 "kernel void write_one(device float *v [[buffer(0)]], uint i [[thread_position_in_grid]]) { v[i]=1.0f; }"
                 options:nil error:&error];
            id<MTLComputePipelineState> state = [device newComputePipelineStateWithFunction:
                [compute newFunctionWithName:@"write_one"] error:&error];
            CHECK(state, "FAIL: wrap shader %s\n", error.localizedDescription.UTF8String);
            command = [queue commandBuffer];
            id<MTLComputeCommandEncoder> dispatch = [command computeCommandEncoder];
            [dispatch setComputePipelineState:state];
            [dispatch setBuffer:colorBuffer offset:0 atIndex:0];
            [dispatch dispatchThreadgroups:MTLSizeMake(1,1,1) threadsPerThreadgroup:MTLSizeMake(1,1,1)];
            [dispatch endEncoding]; [command commit];
            size_t count = records(device.backend, history, NVD_RMAPI_MAX_SUBMISSIONS);
            CHECK(command.status == MTLCommandBufferStatusCompleted && count && firstCB &&
                history[count-1].dispatch_count == 1 && history[count-1].dispatches[0].cb0_gpu_va == firstCB,
                "FAIL: compute CB0 did not wrap after 512 draws\n");
            free(history);
            puts("PASS: compute reuses CB0 slot zero after 512 draws");
        }
        return 0;
    }
}
