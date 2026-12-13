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
#include "nvd_air_compiler.h"
#include "nouveau/headers/drf.h"
#include "nouveau/headers/nvidia/classes/cl9097tex.h"
#include "nouveau/headers/nvidia/classes/cla097tex.h"
#include "nouveau/headers/nvidia/classes/clc597.h"
#include "nouveau/headers/nvidia/classes/clc5c0.h"
#include "nouveau/headers/nvidia/classes/clb197tex.h"

@protocol NVDFragmentBindingSPI <MTLRenderCommandEncoder>
- (void)setFragmentTexture:(id<MTLTexture>)texture atTextureIndex:(NSUInteger)textureIndex
              samplerState:(id<MTLSamplerState>)sampler atSamplerIndex:(NSUInteger)samplerIndex;
@end

@protocol NVDTriangleDevice <MTLDevice>
+ (instancetype)newOfflineRmapiDevice;
- (instancetype)initWithBackend:(nvd_backend_t *)backend ownsBackend:(BOOL)owns;
- (nvd_backend_t *)backend;
@end
#define CHECK(x, ...) do { if (!(x)) { fprintf(stderr, __VA_ARGS__); return 1; } } while(0)

// Inspect the actual pages referenced by a draw and two dispatches. The
// second dispatch unbinds the middle texture and replaces sampler seven.
static int checkPools(const nvd_rmapi_submission_record_t *record, nvd_backend_t *backend,
                      const void *(*map)(const nvd_backend_t *, uint64_t, size_t),
                      uint64_t first, uint64_t second)
{
    unsigned launches = 0, tables = 0;
    uint64_t addresses[6] = {0};
    const uint32_t zero[8] = {0};
    for (size_t i = 0; i < record->pb_dword_count;) {
        uint32_t header = record->pb_dwords[i++], sub = (header >> 13) & 7;
        uint32_t method = (header & 0x1fff) * 4;
        if ((header >> 29) == NVD_PB_OP_IMMD) continue;
        uint32_t len = (header >> 16) & 0x1fff;
        CHECK(len && i + len <= record->pb_dword_count, "FAIL: truncated sample packet\n");
        const uint32_t *w = record->pb_dwords + i;
        i += len;
        BOOL compute = sub == NVD_SUBCH_COMPUTE;
        if (sub && !compute) continue;
        if (method == (compute ? NVC5C0_SEND_PCAS_A : NVC597_DRAW_VERTEX_ARRAY_BEGIN_END_B)) {
            CHECK(tables == 2 * (launches + 1) && compute == (launches != 0),
                "FAIL: launch before binding both tables\n");
            launches++;
            continue;
        }
        BOOL tic = method == (compute ? NVC5C0_SET_TEX_HEADER_POOL_A : NVC597_SET_TEX_HEADER_POOL_A);
        if (!tic && method != (compute ? NVC5C0_SET_TEX_SAMPLER_POOL_A : NVC597_SET_TEX_SAMPLER_POOL_A))
            continue;
        CHECK(tables < 6 && tables == 2 * launches + !tic && compute == (launches != 0) &&
              len == 3 && w[2] == NVD_AIR_SAMPLE_POOL_INDEX + 7, "FAIL: sample pool limit/order\n");
        uint64_t va = ((uint64_t)w[0] << 32) | w[1];
        for (unsigned j = 0; j < tables; j++)
            CHECK(va != addresses[j], "FAIL: descriptor pages reused before fence\n");
        addresses[tables++] = va;
        const uint32_t *pool = map(backend, va, (w[2] + 1) * 32);
        CHECK(pool && !memcmp(pool, zero, 32), "FAIL: reserved descriptor\n");
        for (unsigned slot = 0; slot < 8; slot++) {
            const uint32_t *entry = pool + 8 * (NVD_AIR_SAMPLE_POOL_INDEX + slot);
            BOOL middle = tic ? (slot == 1 && launches != 2) : slot == 2;
            if ((slot || (!tic && !compute)) && slot != 7 && !middle) {
                CHECK(!memcmp(entry, zero, 32), "FAIL: stale descriptor %u\n", slot);
            } else if (tic) {
                uint64_t address = ((uint64_t)NVVAL_MW_GET(entry, NVB197, TEXHEAD_PITCH, ADDRESS_BITS47TO32) << 32) |
                    ((uint64_t)NVVAL_MW_GET(entry, NVB197, TEXHEAD_PITCH, ADDRESS_BITS31TO5) << 5);
                CHECK(address == ((slot == 1 || (slot == 7 && launches != 1)) ? second : first),
                    "FAIL: texture slot %u on launch %u\n", slot, launches);
            } else {
                BOOL pixel = !slot || (slot == 7 && launches == 2);
                CHECK(NVVAL_GET(entry[0], NV9097, TEXSAMP0, MAX_ANISOTROPY) == (pixel ? 4 : 7),
                    "FAIL: sampler slot %u on launch %u\n", slot, launches);
            }
        }
    }
    CHECK(launches == 3 && tables == 6, "FAIL: missing sample pools\n");
    return 0;
}

static int checkVertexFetch(const nvd_rmapi_submission_record_t *record, id<MTLBuffer> vertices,
                            id<MTLBuffer> indices)
{
    // Decode actual incrementing C597 packets. Reset after each launch to
    // require fresh stream addresses and sizes even when reusing the PSO.
    uint32_t words[0x2000];
    memset(words, 0xff, sizeof(words));
    unsigned draws = 0;
    for (size_t i = 0; i < record->pb_dword_count;) {
        uint32_t header = record->pb_dwords[i++], count = (header >> 16) & 0x1fff;
        if (header >> 29 == NVD_PB_OP_IMMD) continue;
        CHECK(count && i + count <= record->pb_dword_count, "FAIL: truncated vertex packet\n");
        if (!((header >> 13) & 7) && (header >> 29) == NVD_PB_OP_INC) {
            for (unsigned j = 0; j < count; j++) {
                unsigned method = (header & 0x1fff) + j;
                CHECK(method < 0x2000, "FAIL: vertex method range\n");
                words[method] = record->pb_dwords[i+j];
                CHECK(method != NVC597_DRAW_VERTEX_ARRAY_BEGIN_END_B / 4, "FAIL: unexpected array draw\n");
                if (method != NVC597_DRAW_INDEX_BUFFER_BEGIN_END_B / 4) continue;
#define WORD(m) words[(m) / 4]
#define PAIR(m) (((uint64_t)WORD(m) << 32) | words[(m) / 4 + 1])
                uint32_t attribute = WORD(NVC597_SET_VERTEX_ATTRIBUTE_A(3));
                CHECK(NVDEF_TEST(attribute, NVC597, SET_VERTEX_ATTRIBUTE_A, SOURCE, ==, ACTIVE) &&
                      NVVAL_GET(attribute, NVC597, SET_VERTEX_ATTRIBUTE_A, STREAM) == 5 &&
                      NVVAL_GET(attribute, NVC597, SET_VERTEX_ATTRIBUTE_A, OFFSET) == 4 &&
                      NVDEF_TEST(attribute, NVC597, SET_VERTEX_ATTRIBUTE_A, COMPONENT_BIT_WIDTHS, ==, R32_G32_B32_A32) &&
                      NVDEF_TEST(attribute, NVC597, SET_VERTEX_ATTRIBUTE_A, NUMERICAL_TYPE, ==, NUM_FLOAT) &&
                      NVDEF_TEST(WORD(NVC597_SET_VERTEX_ATTRIBUTE_A(7)), NVC597, SET_VERTEX_ATTRIBUTE_A, SOURCE, ==, ACTIVE) &&
                      NVVAL_GET(WORD(NVC597_SET_VERTEX_ATTRIBUTE_A(7)), NVC597, SET_VERTEX_ATTRIBUTE_A, STREAM) == 5 &&
                      NVVAL_GET(WORD(NVC597_SET_VERTEX_ATTRIBUTE_A(7)), NVC597, SET_VERTEX_ATTRIBUTE_A, OFFSET) == 20 &&
                      NVDEF_TEST(WORD(NVC597_SET_VERTEX_ATTRIBUTE_A(7)), NVC597, SET_VERTEX_ATTRIBUTE_A, COMPONENT_BIT_WIDTHS, ==, R8_G8_B8_A8) &&
                      NVDEF_TEST(WORD(NVC597_SET_VERTEX_ATTRIBUTE_A(7)), NVC597, SET_VERTEX_ATTRIBUTE_A, NUMERICAL_TYPE, ==, NUM_UNORM) &&
                      NVDEF_TEST(WORD(NVC597_SET_VERTEX_ATTRIBUTE_A(0)), NVC597, SET_VERTEX_ATTRIBUTE_A, SOURCE, ==, INACTIVE),
                      "FAIL: stage_in attribute 3\n");
                uint32_t format = WORD(NVC597_SET_VERTEX_STREAM_A_FORMAT(5));
                unsigned offset = draws ? 28 : 4;
                CHECK(NVDEF_TEST(format, NVC597, SET_VERTEX_STREAM_A_FORMAT, ENABLE, ==, TRUE) &&
                      NVVAL_GET(format, NVC597, SET_VERTEX_STREAM_A_FORMAT, STRIDE) == 24 &&
                      WORD(NVC597_SET_VERTEX_STREAM_INSTANCE_A(5)) == 0 &&
                      WORD(NVC597_SET_VERTEX_STREAM_A_FREQUENCY(5)) == 1 &&
                      PAIR(NVC597_SET_VERTEX_STREAM_A_LOCATION_A(5)) == vertices.gpuAddress + offset &&
                      PAIR(NVC597_SET_VERTEX_STREAM_SIZE_A(5)) == vertices.length - offset,
                      "FAIL: vertex stream 5 on draw %u\n", draws);
                unsigned indexOffset = draws ? 8 : 2;
                CHECK(PAIR(NVC597_SET_INDEX_BUFFER_A) == indices.gpuAddress + indexOffset &&
                      PAIR(NVC597_SET_INDEX_BUFFER_SIZE_A) == indices.length - indexOffset &&
                      WORD(NVC597_SET_INDEX_BUFFER_E) == (draws ? NVC597_SET_INDEX_BUFFER_E_INDEX_SIZE_FOUR_BYTES :
                          NVC597_SET_INDEX_BUFFER_E_INDEX_SIZE_TWO_BYTES) &&
                      WORD(NVC597_DRAW_INDEX_BUFFER_BEGIN_END_A) == 0 &&
                      WORD(NVC597_DRAW_INDEX_BUFFER_BEGIN_END_B) == 3 && WORD(NVC597_SET_DRAW_CONTROL_B) == 1,
                      "FAIL: index state on draw %u\n", draws);
#undef PAIR
#undef WORD
                draws++;
                memset(words, 0xff, sizeof(words));
            }
        }
        i += count;
    }
    CHECK(draws == 2, "FAIL: expected two indexed draws\n");
    return 0;
}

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
            puts("PASS: compute reuses CB0 slot zero after 512 draws");

            // Inspect the actual tables referenced by two draws in the same
            // submission. A sampler override must not change the shared TIC.
            id<MTLLibrary> sampled = [device newLibraryWithSource:
                @"#include <metal_stdlib>\nusing namespace metal;\n"
                 "fragment float4 sample_pixel(texture2d<float> t [[texture(0)]], sampler s [[sampler(0)]]) "
                 "{ return t.sample(s, float2(0.5f, 0.5f)); }" options:nil error:&error];
            pipelineDesc.fragmentFunction = [sampled newFunctionWithName:@"sample_pixel"];
            blend.blendingEnabled = NO;
            MTLRenderPipelineDescriptor *withDepth = [pipelineDesc copy];
            withDepth.depthAttachmentPixelFormat = MTLPixelFormatDepth32Float_Stencil8;
            withDepth.stencilAttachmentPixelFormat = MTLPixelFormatDepth32Float_Stencil8;
            CHECK([device newRenderPipelineStateWithDescriptor:withDepth error:&error],
                "FAIL: depth/stencil pipeline format declarations: %s\n", error.localizedDescription.UTF8String);
            withDepth.stencilAttachmentPixelFormat = MTLPixelFormatRGBA8Unorm;
            NSError *formatError = nil;
            CHECK(![device newRenderPipelineStateWithDescriptor:withDepth error:&formatError] && formatError,
                "FAIL: color format accepted for stencil\n");
            pipeline = [device newRenderPipelineStateWithDescriptor:pipelineDesc error:&error];
            textureDesc.usage = MTLTextureUsageShaderRead;
            id<MTLTexture> input = [device newTextureWithDescriptor:textureDesc];
            MTLSamplerDescriptor *sd = [MTLSamplerDescriptor new];
            sd.minFilter = sd.magFilter = MTLSamplerMinMagFilterLinear;
            sd.normalizedCoordinates = NO;
            sd.maxAnisotropy = 8;
            id<MTLSamplerState> pixel = [device newSamplerStateWithDescriptor:sd];
            sd.normalizedCoordinates = YES;
            sd.maxAnisotropy = 16;
            id<MTLSamplerState> normalized = [device newSamplerStateWithDescriptor:sd];
            CHECK(pipeline && input && pixel && normalized, "FAIL: sampled pipeline or resources %s\n",
                error.localizedDescription.UTF8String);
            command = [queue commandBuffer];
            encoder = [command renderCommandEncoderWithDescriptor:pass];
            [encoder setRenderPipelineState:pipeline];
            [encoder setVertexBuffer:positions offset:0 atIndex:0];
            id<MTLTexture> __unsafe_unretained inputs[] = {input, nil};
            id<MTLSamplerState> __unsafe_unretained samplers[] = {pixel, normalized};
            [encoder setFragmentTextures:inputs withRange:NSMakeRange(0, 2)];
            [encoder setFragmentSamplerStates:samplers withRange:NSMakeRange(0, 2)];
            const MTLViewport views[] = {{0,0,W,H,0,1}, {2,4,12,16,0,1}};
            const MTLScissorRect scissors[] = {{0,0,W,H}, {2,4,12,16}};
            [encoder setViewports:views count:2];
            [encoder setScissorRects:scissors count:2];
            [encoder setFrontFacingWinding:MTLWindingCounterClockwise];
            [encoder setCullMode:MTLCullModeBack];
            [encoder setDepthClipMode:MTLDepthClipModeClamp];
            [encoder setTriangleFillMode:MTLTriangleFillModeLines];
            [encoder setDepthBias:1 slopeScale:2 clamp:3];
            [encoder setBlendColorRed:0.25 green:0.5 blue:0.75 alpha:1];
            [encoder setStencilFrontReferenceValue:0x123 backReferenceValue:0x456];
            MTLDepthStencilDescriptor *ds = [MTLDepthStencilDescriptor new];
            ds.depthCompareFunction = MTLCompareFunctionNever;
            ds.depthWriteEnabled = YES;
            ds.frontFaceStencil.stencilCompareFunction = MTLCompareFunctionNever;
            ds.backFaceStencil.depthStencilPassOperation = MTLStencilOperationReplace;
            id<MTLDepthStencilState> depthState = [device newDepthStencilStateWithDescriptor:ds];
            CHECK(depthState, "FAIL: depth/stencil state creation\n");
            [encoder setDepthStencilState:depthState];
            [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
            [encoder memoryBarrierWithScope:MTLBarrierScopeTextures afterStages:MTLRenderStageFragment
                               beforeStages:MTLRenderStageFragment];
            [encoder setFragmentSamplerStates:&samplers[1] withRange:NSMakeRange(0, 1)];
            [encoder setViewport:views[0]];
            [encoder setScissorRect:scissors[0]];
            [encoder setCullMode:MTLCullModeNone];
            [encoder setTriangleFillMode:MTLTriangleFillModeFill];
            [encoder setDepthClipMode:MTLDepthClipModeClip];
            [encoder setStencilReferenceValue:7];
            [encoder setDepthStencilState:nil];
            [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
            [encoder endEncoding]; [command commit];
            size_t total = records(device.backend, history, NVD_RMAPI_MAX_SUBMISSIONS);
            CHECK(command.status == MTLCommandBufferStatusCompleted && total == count + 1 &&
                total <= NVD_RMAPI_MAX_SUBMISSIONS, "FAIL: desktop submission %s\n", lastError());
            record = &history[total - 1];
            unsigned draws = 0, tables = 0;
            unsigned disabledTests = 0;
            BOOL extraView = NO, extraRect = NO, barrier = NO, bias = NO, blendConstant = NO;
            uint32_t cull = 0, face = 0, fill = 0, clip = 0, front = 0, back = 0;
            for (size_t i = 0; i < record->pb_dword_count;) {
                uint32_t header = record->pb_dwords[i++], len = (header >> 16) & 0x1fff;
                uint32_t method = (header & 0x1fff) * 4;
                CHECK(len && i + len <= record->pb_dword_count, "FAIL: desktop packet length\n");
                const uint32_t *w = record->pb_dwords + i;
                i += len;
                if ((header >> 13) & 7) continue;
                if (method == NVC597_SET_TEX_SAMPLER_POOL_A && len == 3) {
                    uint64_t address = ((uint64_t)w[0] << 32) | w[1];
                    const uint32_t *tsc = map(device.backend, address + 32 * NVD_AIR_SAMPLE_POOL_INDEX, 32);
                    CHECK(tsc && tables == draws &&
                        NVVAL_GET(tsc[0], NV9097, TEXSAMP0, MAX_ANISOTROPY) == (draws ? 7 : 4) &&
                        NVDEF_TEST(tsc[1], NV9097, TEXSAMP1, MIN_FILTER, ==, MIN_ANISO) &&
                        NVVAL_GET(tsc[1], NVA097, TEXSAMP1, FLOAT_COORD_NORMALIZATION) == !draws &&
                        NVVAL_GET(tsc[1], NV9097, TEXSAMP1, TRILIN_OPT) == (draws ? 0 : 6),
                        "FAIL: TSC for draw %u\n", draws);
                    tables++;
                }
                if (method == NVC597_SET_VIEWPORT_SCALE_X(1)) extraView = len == 6 && !draws;
                if (method == NVC597_SET_SCISSOR_HORIZONTAL(1)) extraRect = w[0] == (14 << 16) + 2 && !draws;
                if (method == NVC597_INVALIDATE_TEXTURE_DATA_CACHE && draws == 1 && tables == 1) barrier = YES;
                if (method == NVC597_SET_DEPTH_BIAS) bias = w[0] == 0x3f800000;
                if (method == NVC597_SET_BLEND_CONST_RED) blendConstant = len == 4 && w[0] == 0x3e800000;
                if (method == NVC597_OGL_SET_CULL) cull = w[0];
                if (method == NVC597_OGL_SET_FRONT_FACE) face = w[0];
                if (method == NVC597_SET_FRONT_POLYGON_MODE) fill = w[0];
                if (method == NVC597_SET_VIEWPORT_CLIP_CONTROL) clip = w[0];
                if (method == NVC597_SET_STENCIL_FUNC_REF) front = w[0];
                if (method == NVC597_SET_BACK_STENCIL_FUNC_REF) back = w[0];
                if (method == NVC597_SET_DEPTH_TEST && !w[0]) disabledTests |= 1;
                if (method == NVC597_SET_DEPTH_WRITE && !w[0]) disabledTests |= 2;
                if (method == NVC597_SET_STENCIL_TEST && !w[0]) disabledTests |= 4;
                if (method == NVC597_DRAW_VERTEX_ARRAY_BEGIN_END_B) {
                    CHECK(disabledTests == 7, "FAIL: color-only draw %u enabled depth or stencil\n", draws);
                    disabledTests = 0;
                    CHECK(cull == !draws && face == NVC597_OGL_SET_FRONT_FACE_V_CCW &&
                        fill == (draws ? NVC597_SET_FRONT_POLYGON_MODE_V_FILL : NVC597_SET_FRONT_POLYGON_MODE_V_LINE) &&
                        NVVAL_GET(clip, NVC597, SET_VIEWPORT_CLIP_CONTROL, GEOMETRY_CLIP) ==
                            (draws ? NVC597_SET_VIEWPORT_CLIP_CONTROL_GEOMETRY_CLIP_FRUSTUM_XYZ_CLIP :
                                     NVC597_SET_VIEWPORT_CLIP_CONTROL_GEOMETRY_CLIP_FRUSTUM_XY_CLIP) &&
                        front == (draws ? 7 : 0x23) && back == (draws ? 7 : 0x56),
                        "FAIL: raster state for draw %u\n", draws);
                    draws++;
                }
            }
            CHECK(tables == 2 && draws == 2 && extraView && extraRect && barrier && bias && blendConstant,
                "FAIL: missing sampler, raster or barrier packets\n");

            puts("PASS: 8x pixel and 16x normalized TSCs, per-draw raster state, viewport arrays and 3D barrier");

            command = [queue commandBuffer];
            encoder = [command renderCommandEncoderWithDescriptor:pass];
            [encoder setFragmentTextures:inputs withRange:NSMakeRange(NSUIntegerMax, 2)];
            [encoder endEncoding]; [command commit];
            CHECK(command.status == MTLCommandBufferStatusError && records(device.backend, NULL, 0) == total,
                "FAIL: overflowing binding range accepted\n");

            // Use distinct texture and sampler indices, including texture(0)
            // without sampler(0) in the fragment stage.
            id<MTLLibrary> multi = [device newLibraryWithSource:
                @"#include <metal_stdlib>\nusing namespace metal;\n"
                 "fragment float4 mix_inputs(texture2d<float> a [[texture(0)]], texture2d<float> b [[texture(7)]],"
                 "sampler p [[sampler(2)]], sampler q [[sampler(7)]]) {"
                 "return a.sample(p,float2(0.25f)) + b.sample(q,float2(0.75f)); }\n"
                 "kernel void mix_compute(texture2d<float> a [[texture(0)]], texture2d<float> b [[texture(7)]],"
                 "sampler p [[sampler(2)]], sampler q [[sampler(7)]], device float4 *out [[buffer(0)]]) {"
                 "out[0] = a.sample(p,float2(0.25f),level(0.0f)) + b.sample(q,float2(0.75f),level(0.0f)); }"
                options:nil error:&error];
            CHECK(multi, "FAIL: multi-input MSL %s\n", error.localizedDescription.UTF8String);
            pipelineDesc.fragmentFunction = [multi newFunctionWithName:@"mix_inputs"];
            pipeline = [device newRenderPipelineStateWithDescriptor:pipelineDesc error:&error];
            CHECK(pipeline, "FAIL: multi-input fragment %s\n", error.localizedDescription.UTF8String);
            state = [device newComputePipelineStateWithFunction:[multi newFunctionWithName:@"mix_compute"] error:&error];
            CHECK(state, "FAIL: multi-input compute %s\n", error.localizedDescription.UTF8String);
            id<MTLBuffer> backing = [device newBufferWithLength:2 * P * H options:MTLResourceStorageModeShared];
            id<MTLTexture> first = [backing newTextureWithDescriptor:textureDesc offset:0 bytesPerRow:P];
            id<MTLTexture> second = [backing newTextureWithDescriptor:textureDesc offset:P * H bytesPerRow:P];
            CHECK(first && second, "FAIL: multi-texture backing\n");
            id<MTLTexture> __unsafe_unretained views2D[] = {first, second};
            id<MTLSamplerState> __unsafe_unretained filters[] = {pixel, nil, normalized};
            command = [queue commandBuffer];
            encoder = [command renderCommandEncoderWithDescriptor:pass];
            [encoder setRenderPipelineState:pipeline];
            [encoder setVertexBuffer:positions offset:0 atIndex:0];
            [encoder setFragmentTextures:views2D withRange:NSMakeRange(0, 2)];
            [encoder setFragmentSamplerStates:filters withRange:NSMakeRange(0, 2)];
            // checkPools verifies the independent slots in the emitted TIC/TSC pages.
            [(id<NVDFragmentBindingSPI>)encoder setFragmentTexture:nil atTextureIndex:2 samplerState:nil atSamplerIndex:0];
            [(id<NVDFragmentBindingSPI>)encoder setFragmentTexture:second atTextureIndex:7
                                                    samplerState:normalized atSamplerIndex:2];
            [encoder setFragmentSamplerState:normalized atIndex:7];
            [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
            [encoder endEncoding];
            dispatch = [command computeCommandEncoder];
            [dispatch setComputePipelineState:state];
            [dispatch setBuffer:colorBuffer offset:0 atIndex:0];
            [dispatch setTextures:views2D withRange:NSMakeRange(0, 2)];
            [dispatch setSamplerStates:filters withRange:NSMakeRange(0, 3)];
            [dispatch setTexture:first atIndex:7];
            [dispatch setSamplerState:normalized atIndex:7];
            [dispatch dispatchThreadgroups:MTLSizeMake(1,1,1) threadsPerThreadgroup:MTLSizeMake(1,1,1)];
            [dispatch setTexture:nil atIndex:1];
            [dispatch setTexture:second atIndex:7];
            [dispatch setSamplerState:pixel atIndex:7];
            [dispatch dispatchThreadgroups:MTLSizeMake(1,1,1) threadsPerThreadgroup:MTLSizeMake(1,1,1)];
            [dispatch endEncoding]; [command commit];
            CHECK(command.status == MTLCommandBufferStatusCompleted &&
                records(device.backend, history, NVD_RMAPI_MAX_SUBMISSIONS) == total + 1 &&
                history[total].dispatch_count == 2, "FAIL: mixed submission %s\n", lastError());
            if (checkPools(&history[total], device.backend, map, backing.gpuAddress, backing.gpuAddress + P * H))
                return 1;
            command = [queue commandBuffer];
            dispatch = [command computeCommandEncoder];
            [dispatch setSamplerStates:filters withRange:NSMakeRange(NVD_MAX_SAMPLER_BINDINGS - 1, 2)];
            [dispatch endEncoding]; [command commit];
            CHECK(command.status == MTLCommandBufferStatusError && records(device.backend, NULL, 0) == total + 1,
                  "FAIL: invalid compute sampler range accepted\n");
            command = [queue commandBuffer];
            dispatch = [command computeCommandEncoder];
            [dispatch setComputePipelineState:state];
            [dispatch setBuffer:colorBuffer offset:0 atIndex:0];
            [dispatch setTexture:first atIndex:0];
            [dispatch setTexture:second atIndex:7];
            [dispatch setSamplerStates:filters withRange:NSMakeRange(0, 3)];
            [dispatch dispatchThreadgroups:MTLSizeMake(1,1,1) threadsPerThreadgroup:MTLSizeMake(1,1,1)];
            [dispatch endEncoding]; [command commit];
            CHECK(command.status == MTLCommandBufferStatusError && records(device.backend, NULL, 0) == total + 1,
                  "FAIL: missing compute sampler(7) accepted\n");
            command = [queue commandBuffer];
            encoder = [command renderCommandEncoderWithDescriptor:pass];
            [encoder setRenderPipelineState:pipeline];
            [encoder setVertexBuffer:positions offset:0 atIndex:0];
            [encoder setFragmentTexture:first atIndex:0];
            [encoder setFragmentTexture:second atIndex:7];
            [encoder setFragmentSamplerState:pixel atIndex:2];
            [encoder setFragmentSamplerState:normalized atIndex:7];
            [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
            [encoder setFragmentTexture:nil atIndex:7];
            [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
            [encoder endEncoding]; [command commit];
            CHECK(command.status == MTLCommandBufferStatusError && records(device.backend, NULL, 0) == total + 1,
                  "FAIL: missing fragment texture(7) accepted or earlier draw submitted\n");
            puts("PASS: compiled multi-input shaders, missing fragment texture(7) and compute sampler(7) rejected");
            puts("PASS: sparse fragment and compute TIC/TSC slots 0..7, independent snapshots, unbind and bounds");

            id<MTLLibrary> fetchLibrary = [device newLibraryWithSource:
                @"#include <metal_stdlib>\nusing namespace metal;\n"
                 "struct Input { float4 p [[attribute(3)]]; float4 c [[attribute(7)]]; };\n"
                 "vertex float4 fetch_position(Input v [[stage_in]]) { return v.p + v.c * 0.000001f; }\n"
                options:nil error:&error];
            CHECK(fetchLibrary, "FAIL: stage_in MSL %s\n", error.localizedDescription.UTF8String);
            MTLRenderPipelineDescriptor *desc = [MTLRenderPipelineDescriptor new];
            desc.vertexFunction = [fetchLibrary newFunctionWithName:@"fetch_position"];
            desc.fragmentFunction = [library newFunctionWithName:@"tri_fragment"];
            desc.colorAttachments[0].pixelFormat = texture.pixelFormat;
            CHECK(![device newRenderPipelineStateWithDescriptor:desc error:&error] && error,
                  "FAIL: missing stage_in attribute accepted\n");
            desc.vertexDescriptor = [MTLVertexDescriptor vertexDescriptor];
            MTLVertexDescriptor *vd = desc.vertexDescriptor;
            vd.attributes[3].bufferIndex = 5;
            vd.attributes[3].offset = 4;
            vd.attributes[3].format = MTLVertexFormatFloat4;
            vd.attributes[7].bufferIndex = 5;
            vd.attributes[7].offset = 20;
            vd.attributes[7].format = MTLVertexFormatUChar4Normalized;
            vd.layouts[5].stride = 24;
            vd.layouts[5].stepFunction = MTLVertexStepFunctionPerVertex;
            id<MTLRenderPipelineState> fetchPSO = [device newRenderPipelineStateWithDescriptor:desc error:&error];
            CHECK(fetchPSO, "FAIL: stage_in PSO %s\n", error.localizedDescription.UTF8String);
            vd.attributes[3].format = MTLVertexFormatUInt4;
            CHECK(![device newRenderPipelineStateWithDescriptor:desc error:&error] && error,
                  "FAIL: mismatched stage_in format accepted\n");
            vd.layouts[5].stride = 12; // Must not affect the compiled pipeline.
            const uint16_t elements[] = {0, 0, 1, 2, 0, 0, 1, 0, 2, 0};
            id<MTLBuffer> indices = [device newBufferWithBytes:elements length:sizeof(elements)
                options:MTLResourceStorageModeShared];
            id<MTLBuffer> stream = [device newBufferWithLength:128 options:MTLResourceStorageModeShared];
            CHECK(indices && stream.contents, "FAIL: indexed buffers\n");
            for (unsigned i = 0; i < 4; i++)
                memcpy((uint8_t *)stream.contents + 8 + i * 24, vertices[i], sizeof(vertices[i]));
            command = [queue commandBuffer];
            encoder = [command renderCommandEncoderWithDescriptor:pass];
            [encoder setRenderPipelineState:fetchPSO];
            [encoder setFragmentBuffer:colorBuffer offset:0 atIndex:0];
            [encoder setVertexBuffer:stream offset:4 atIndex:5];
            [encoder drawIndexedPrimitives:MTLPrimitiveTypeTriangle indexCount:3 indexType:MTLIndexTypeUInt16
                               indexBuffer:indices indexBufferOffset:2];
            [encoder setVertexBufferOffset:28 atIndex:5];
            [encoder drawIndexedPrimitives:MTLPrimitiveTypeTriangle indexCount:3 indexType:MTLIndexTypeUInt32
                               indexBuffer:indices indexBufferOffset:8 instanceCount:1];
            [encoder endEncoding]; [command commit]; [command waitUntilCompleted];
            CHECK(command.status == MTLCommandBufferStatusCompleted && total + 2 <= NVD_RMAPI_MAX_SUBMISSIONS &&
                  records(device.backend, history, NVD_RMAPI_MAX_SUBMISSIONS) == total + 2,
                  "FAIL: stage_in submission %s / %s\n", command.error.localizedDescription.UTF8String, lastError());
            if (checkVertexFetch(&history[total + 1], stream, indices)) return 1;
            free(history);
            for (unsigned invalid = 0; invalid < 3; invalid++) {
                command = [queue commandBuffer];
                encoder = [command renderCommandEncoderWithDescriptor:pass];
                [encoder setRenderPipelineState:fetchPSO];
                [encoder setFragmentBuffer:colorBuffer offset:0 atIndex:0];
                if (invalid) [encoder setVertexBuffer:stream offset:4 atIndex:5];
                [encoder drawIndexedPrimitives:MTLPrimitiveTypeTriangle indexCount:3 indexType:MTLIndexTypeUInt16
                                   indexBuffer:indices indexBufferOffset:invalid == 1 ? 1 : invalid == 2 ? 16 : 2];
                [encoder endEncoding]; [command commit];
                CHECK(command.status == MTLCommandBufferStatusError && records(device.backend, NULL, 0) == total + 2,
                      "FAIL: invalid indexed draw %u reached submission\n", invalid);
            }
            puts("PASS: stage_in C597 attribute and stream words, UInt16/UInt32 indexed draws, offsets and bounds");
        }
        return 0;
    }
}
