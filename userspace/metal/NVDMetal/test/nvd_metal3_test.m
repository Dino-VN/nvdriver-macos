/* SPDX-License-Identifier: MIT
 *
 * Comprehensive offline host test suite for Metal 3 / Metal 3.2 API surfaces:
 *   1. Capability gating (MTLGPUFamilyMetal3, Tier 2 argument buffers, counter sampling, honest HW flags)
 *   2. MTLArgumentEncoder (Tier 1 & Tier 2): buffers, textures, samplers, constants,
 *      arrays, nested encoders, ICBs, pipelines, stable non-zero gpuResourceID
 *   3. MTLIndirectCommandBuffer: render & compute record/reset/copy/optimize/replay
 *      (direct range & indirect buffer range)
 *   4. Fast Resource Loading (MTLIOCommandQueue / Buffer / FileHandle):
 *      raw + compressed (LZ4, LZFSE, Zlib, LZMA, LZBitmap via MTLIOCompressionContext &
 *      raw libcompression), textures, scratch allocator, event sync, cancel, error handling,
 *      concurrent queues + barriers
 *   5. MTLCounterSampleBuffer, GPU timestamps, pass-attachment sampling, blit resolve,
 *      command buffer timing & MTLCommandBufferErrorOptionEncoderExecutionStatus diagnostics
 *   6. MTLParallelRenderCommandEncoder (multi-threaded sub-encoder recording + store actions)
 *   7. MTLResidencySet (uncommitted vs committed lifecycle, queue & command buffer hooks)
 */

#import <Foundation/Foundation.h>
#import <IOKit/IOKitLib.h>
#import <Metal/Metal.h>

#include <compression.h>
#include <dlfcn.h>
#include <objc/runtime.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#import "NVDMTLMetal3.h"
#include "nvd_mock_backend.h"
#include "nvd_rmapi_backend.h"

#define CHECK(cond, fmt, ...)                                                   \
    do {                                                                        \
        if (!(cond)) {                                                          \
            NSString *_msg = [NSString stringWithFormat:@fmt, ##__VA_ARGS__];   \
            fprintf(stderr, "FAIL [%s:%d]: %s\n", __FILE__, __LINE__,           \
                    _msg.UTF8String);                                           \
            return EXIT_FAILURE;                                                \
        }                                                                       \
    } while (0)

typedef void (*fn_get_stats_t)(const nvd_backend_t *, nvd_mock_stats_t *);
typedef size_t (*fn_get_records_t)(const nvd_backend_t *, nvd_mock_cmd_record_t *, size_t);
typedef void (*fn_reset_records_t)(nvd_backend_t *);
typedef void (*fn_rmapi_get_stats_t)(const nvd_backend_t *, nvd_rmapi_stats_t *);

@interface NVDTestScratchBuffer : NSObject <MTLIOScratchBuffer>
@property (nonatomic, strong) id<MTLBuffer> buffer;
@end
@implementation NVDTestScratchBuffer
@end

@interface NVDTestScratchAllocator : NSObject <MTLIOScratchBufferAllocator>
@property (nonatomic, strong) id<MTLDevice> device;
@property (nonatomic) BOOL failNext;
@property (nonatomic) NSUInteger allocCount;
@property (nonatomic) NSUInteger lastMinSize;
@end

@implementation NVDTestScratchAllocator
- (nullable id<MTLIOScratchBuffer>)newScratchBufferWithMinimumSize:(NSUInteger)minimumSize
{
    _allocCount++;
    _lastMinSize = minimumSize;
    if (_failNext)
        return nil;
    id<MTLBuffer> buf = [_device newBufferWithLength:minimumSize options:MTLResourceStorageModeShared];
    if (!buf)
        return nil;
    NVDTestScratchBuffer *s = [[NVDTestScratchBuffer alloc] init];
    s.buffer = buf;
    return s;
}
@end

@protocol NVDDeviceHWFlags <MTLDevice>
- (BOOL)supportsMeshShaders;
- (BOOL)supportsObjectShaders;
@end

/* --------------------------------------------------------------------------
 * 1. Capability Gating
 * -------------------------------------------------------------------------- */
static int test_capabilities(id<MTLDevice> device)
{
    CHECK([device supportsFamily:MTLGPUFamilyCommon1], "Common1");
    CHECK([device supportsFamily:MTLGPUFamilyCommon2], "Common2");
    CHECK([device supportsFamily:MTLGPUFamilyCommon3], "Common3");
    CHECK([device supportsFamily:MTLGPUFamilyMac1], "Mac1");
    CHECK([device supportsFamily:MTLGPUFamilyMac2], "Mac2");
    CHECK([device supportsFamily:MTLGPUFamilyMetal3], "MTLGPUFamilyMetal3 must be YES");
    CHECK(![device supportsFamily:MTLGPUFamilyApple1], "Apple1 must be NO");

    CHECK(device.argumentBuffersSupport == MTLArgumentBuffersTier2,
          "argumentBuffersSupport must be Tier 2 (got %lu)",
          (unsigned long)device.argumentBuffersSupport);

    /* Honest hardware flags */
    CHECK(!device.supportsRaytracing, "supportsRaytracing must stay NO");
    CHECK(!device.supportsRaytracingFromRender, "supportsRaytracingFromRender must stay NO");
    id<NVDDeviceHWFlags> hw = (id<NVDDeviceHWFlags>)device;
    CHECK(![hw supportsMeshShaders], "supportsMeshShaders must stay NO");
    CHECK(![hw supportsObjectShaders], "supportsObjectShaders must stay NO");

    /* Counter sampling points */
    CHECK([device supportsCounterSampling:MTLCounterSamplingPointAtStageBoundary], "stage boundary");
    CHECK([device supportsCounterSampling:MTLCounterSamplingPointAtDrawBoundary], "draw boundary");
    CHECK([device supportsCounterSampling:MTLCounterSamplingPointAtDispatchBoundary], "dispatch boundary");
    CHECK([device supportsCounterSampling:MTLCounterSamplingPointAtBlitBoundary], "blit boundary");
    CHECK(![device supportsCounterSampling:MTLCounterSamplingPointAtTileDispatchBoundary], "tile boundary must be NO");

    puts("  PASS: Metal 3 capability gating & honest hardware flags");
    return EXIT_SUCCESS;
}

/* --------------------------------------------------------------------------
 * 2. MTLArgumentEncoder (Tier 1 & Tier 2)
 * -------------------------------------------------------------------------- */
static int test_argument_encoder(id<MTLDevice> device)
{
    /* Descriptors in non-sorted index order to test sorting & layout calculation */
    MTLArgumentDescriptor *dConst = [MTLArgumentDescriptor argumentDescriptor];
    dConst.dataType = MTLDataTypeFloat4;
    dConst.index = 5;

    MTLArgumentDescriptor *dBuf = [MTLArgumentDescriptor argumentDescriptor];
    dBuf.dataType = MTLDataTypePointer;
    dBuf.index = 0;

    MTLArgumentDescriptor *dTexArr = [MTLArgumentDescriptor argumentDescriptor];
    dTexArr.dataType = MTLDataTypeTexture;
    dTexArr.textureType = MTLTextureType2D;
    dTexArr.index = 1;
    dTexArr.arrayLength = 2;

    MTLArgumentDescriptor *dSamp = [MTLArgumentDescriptor argumentDescriptor];
    dSamp.dataType = MTLDataTypeSampler;
    dSamp.index = 3;

    MTLArgumentDescriptor *dICB = [MTLArgumentDescriptor argumentDescriptor];
    dICB.dataType = MTLDataTypeIndirectCommandBuffer;
    dICB.index = 4;

    MTLArgumentDescriptor *dUInt = [MTLArgumentDescriptor argumentDescriptor];
    dUInt.dataType = MTLDataTypeUInt;
    dUInt.index = 6;

    MTLArgumentDescriptor *dNestedPtr = [MTLArgumentDescriptor argumentDescriptor];
    dNestedPtr.dataType = MTLDataTypePointer;
    dNestedPtr.index = 7;

    MTLArgumentDescriptor *dCompPSO = [MTLArgumentDescriptor argumentDescriptor];
    dCompPSO.dataType = MTLDataTypeComputePipeline;
    dCompPSO.index = 8;

    id<MTLArgumentEncoder> enc = [device newArgumentEncoderWithArguments:@[
        dConst, dBuf, dTexArr, dSamp, dICB, dUInt, dNestedPtr, dCompPSO
    ]];
    CHECK(enc != nil, "newArgumentEncoderWithArguments returned nil");
    CHECK(enc.device == device, "encoder device mismatch");
    CHECK(enc.alignment >= 16, "Float4 requires >=16 alignment (got %lu)", (unsigned long)enc.alignment);
    CHECK(enc.encodedLength >= 80 && (enc.encodedLength % enc.alignment) == 0,
          "invalid encodedLength=%lu alignment=%lu",
          (unsigned long)enc.encodedLength, (unsigned long)enc.alignment);
    enc.label = @"TestArgEncoder";
    CHECK([enc.label isEqualToString:@"TestArgEncoder"], "label round-trip");

    /* Register nested argument descriptors for slot 7 and verify nested encoder */
    MTLArgumentDescriptor *nBuf = [MTLArgumentDescriptor argumentDescriptor];
    nBuf.dataType = MTLDataTypePointer;
    nBuf.index = 0;
    MTLArgumentDescriptor *nScalar = [MTLArgumentDescriptor argumentDescriptor];
    nScalar.dataType = MTLDataTypeUInt;
    nScalar.index = 1;
    [(id)enc setNestedArgumentDescriptors:@[nBuf, nScalar] forBufferAtIndex:7];

    CHECK([enc newArgumentEncoderForBufferAtIndex:1] == nil, "texture slot must not yield nested encoder");
    id<MTLArgumentEncoder> nested = [enc newArgumentEncoderForBufferAtIndex:7];
    CHECK(nested != nil && nested.encodedLength >= 16, "nested argument encoder failed");

    /* Create resources to encode */
    id<MTLBuffer> argBuf = [device newBufferWithLength:enc.encodedLength * 2 options:MTLResourceStorageModeShared];
    id<MTLBuffer> nestedBuf = [device newBufferWithLength:nested.encodedLength options:MTLResourceStorageModeShared];
    id<MTLBuffer> dataBuf = [device newBufferWithLength:1024 options:MTLResourceStorageModeShared];
    CHECK(argBuf && nestedBuf && dataBuf, "buffer allocation");

    MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
                                                                                  width:4 height:4 mipmapped:NO];
    id<MTLTexture> tex0 = [device newTextureWithDescriptor:td];
    id<MTLTexture> tex1 = [device newTextureWithDescriptor:td];
    CHECK(tex0 && tex1, "texture allocation");
    CHECK(tex0.gpuResourceID._impl != 0 && tex1.gpuResourceID._impl != 0,
          "textures must have non-zero gpuResourceID");
    CHECK(tex0.gpuResourceID._impl != tex1.gpuResourceID._impl,
          "distinct textures must have distinct gpuResourceID");
    CHECK(tex0.gpuResourceID._impl == tex0.gpuResourceID._impl,
          "texture gpuResourceID must be stable");

    MTLSamplerDescriptor *sd = [[MTLSamplerDescriptor alloc] init];
    sd.supportArgumentBuffers = YES;
    sd.minFilter = MTLSamplerMinMagFilterLinear;
    sd.magFilter = MTLSamplerMinMagFilterLinear;
    id<MTLSamplerState> samp = [device newSamplerStateWithDescriptor:sd];
    CHECK(samp != nil, "sampler with supportArgumentBuffers=YES must succeed");
    CHECK(samp.gpuResourceID._impl != 0, "sampler must have non-zero gpuResourceID");
    CHECK(samp.gpuResourceID._impl != tex0.gpuResourceID._impl, "sampler ID must be unique");

    MTLIndirectCommandBufferDescriptor *icbDesc = [[MTLIndirectCommandBufferDescriptor alloc] init];
    icbDesc.commandTypes = MTLIndirectCommandTypeConcurrentDispatch;
    id<MTLIndirectCommandBuffer> icb =
        [device newIndirectCommandBufferWithDescriptor:icbDesc maxCommandCount:4 options:MTLResourceStorageModeShared];
    CHECK(icb != nil && icb.gpuResourceID._impl != 0, "ICB gpuResourceID");

    NVDMTLDevice *nvdDev = (NVDMTLDevice *)device;
    id<MTLLibrary> stubLib = [nvdDev newOfflineLibraryWithFunctions:@{ @"k": [NSData data] }
                                                             irKind:NVD_SHADER_IR_STUB];
    id<MTLFunction> stubFn = [stubLib newFunctionWithName:@"k"];
    NSError *err = nil;
    id<MTLComputePipelineState> pso = [device newComputePipelineStateWithFunction:stubFn error:&err];
    CHECK(pso != nil && pso.gpuResourceID._impl != 0, "ComputePSO gpuResourceID");

    /* Verify NVDMTLFunction newArgumentEncoderWithBufferIndex: */
    MTLArgument *refl = nil;
    id<MTLArgumentEncoder> fnEnc = [stubFn newArgumentEncoderWithBufferIndex:0 reflection:&refl];
    CHECK(fnEnc != nil && fnEnc.encodedLength >= 8, "NVDMTLFunction newArgumentEncoderWithBufferIndex");

    /* Encode nested buffer */
    [nested setArgumentBuffer:nestedBuf offset:0];
    [nested setBuffer:dataBuf offset:64 atIndex:0];
    uint32_t *nestedScalar = (uint32_t *)[nested constantDataAtIndex:1];
    CHECK(nestedScalar != NULL, "nested constantDataAtIndex");
    *nestedScalar = 0xCAFEBABEu;

    uint64_t nestedAddr = 0;
    memcpy(&nestedAddr, nestedBuf.contents, sizeof(uint64_t));
    CHECK(nestedAddr == dataBuf.gpuAddress + 64, "nested buffer gpuAddress mismatch");

    /* Encode parent argument buffer at arrayElement 1 (non-zero offset!) */
    [enc setArgumentBuffer:argBuf startOffset:0 arrayElement:1];
    [enc setBuffer:dataBuf offset:128 atIndex:0];
    id<MTLTexture> texArr[2] = { tex0, tex1 };
    [enc setTextures:texArr withRange:NSMakeRange(1, 2)];
    [enc setSamplerState:samp atIndex:3];
    [enc setIndirectCommandBuffer:icb atIndex:4];
    float *f4 = (float *)[enc constantDataAtIndex:5];
    CHECK(f4 != NULL, "Float4 constantDataAtIndex");
    f4[0] = 1.5f; f4[1] = -2.25f; f4[2] = 3.75f; f4[3] = 4.0f;
    uint32_t *u1 = (uint32_t *)[enc constantDataAtIndex:6];
    CHECK(u1 != NULL, "UInt constantDataAtIndex");
    *u1 = 42u;
    [enc setBuffer:nestedBuf offset:0 atIndex:7];
    [enc setComputePipelineState:pso atIndex:8];

    /* Read back raw encoded bytes at element 1 */
    const uint8_t *base = (const uint8_t *)argBuf.contents + enc.encodedLength;
    uint64_t rBuf = 0, rTex0 = 0, rTex1 = 0, rSamp = 0, rICB = 0;
    memcpy(&rBuf,  base + 0,  8);
    memcpy(&rTex0, base + 8,  8);
    memcpy(&rTex1, base + 16, 8);
    memcpy(&rSamp, base + 24, 8);
    memcpy(&rICB,  base + 32, 8);
    CHECK(rBuf  == dataBuf.gpuAddress + 128, "encoded buffer gpuAddress+offset mismatch");
    CHECK(rTex0 == tex0.gpuResourceID._impl, "encoded tex0 gpuResourceID mismatch");
    CHECK(rTex1 == tex1.gpuResourceID._impl, "encoded tex1 gpuResourceID mismatch");
    CHECK(rSamp == samp.gpuResourceID._impl, "encoded sampler gpuResourceID mismatch");
    CHECK(rICB  == icb.gpuResourceID._impl,  "encoded ICB gpuResourceID mismatch");
    CHECK(f4[0] == 1.5f && f4[3] == 4.0f && *u1 == 42u, "encoded constants mismatch");

    /* Verify element 0 remained untouched (zeros) */
    uint64_t elem0 = 0xDEADBEEFULL;
    memcpy(&elem0, argBuf.contents, 8);
    CHECK(elem0 == 0, "arrayElement 0 was unexpectedly overwritten");

    puts("  PASS: MTLArgumentEncoder Tier 2 (buffers, textures, samplers, constants, nested, ICB, PSO)");
    return EXIT_SUCCESS;
}

/* --------------------------------------------------------------------------
 * 3. MTLIndirectCommandBuffer (Render & Compute record / reset / copy / replay)
 * -------------------------------------------------------------------------- */
static int test_indirect_command_buffer(id<MTLDevice> mockDevice,
                                        id<MTLDevice> rmapiDevice,
                                        fn_get_records_t get_records,
                                        fn_reset_records_t reset_records,
                                        fn_rmapi_get_stats_t rmapi_get_stats)
{
    id<MTLDevice> device = mockDevice;
    NVDMTLDevice *nvdDev = (NVDMTLDevice *)device;

    /* Invalid descriptor checks */
    MTLIndirectCommandBufferDescriptor *badDesc = [[MTLIndirectCommandBufferDescriptor alloc] init];
    badDesc.commandTypes = 0;
    CHECK([device newIndirectCommandBufferWithDescriptor:badDesc maxCommandCount:4 options:0] == nil,
          "empty commandTypes must fail");
    badDesc.commandTypes = MTLIndirectCommandTypeDraw | MTLIndirectCommandTypeConcurrentDispatch;
    CHECK([device newIndirectCommandBufferWithDescriptor:badDesc maxCommandCount:4 options:0] == nil,
          "mixed render+compute commandTypes must fail");
    badDesc.commandTypes = MTLIndirectCommandTypeDraw;
    CHECK([device newIndirectCommandBufferWithDescriptor:badDesc maxCommandCount:0 options:0] == nil,
          "maxCommandCount==0 must fail");

    /* --- Compute ICB --- */
    MTLIndirectCommandBufferDescriptor *cDesc = [[MTLIndirectCommandBufferDescriptor alloc] init];
    cDesc.commandTypes = MTLIndirectCommandTypeConcurrentDispatch | MTLIndirectCommandTypeConcurrentDispatchThreads;
    cDesc.inheritPipelineState = NO;
    cDesc.inheritBuffers = NO;
    cDesc.maxKernelBufferBindCount = 4;

    id<MTLIndirectCommandBuffer> cICB =
        [device newIndirectCommandBufferWithDescriptor:cDesc maxCommandCount:4 options:MTLResourceStorageModeShared];
    CHECK(cICB != nil && cICB.size == 4 && cICB.gpuResourceID._impl != 0, "compute ICB creation");
    CHECK([cICB indirectRenderCommandAtIndex:0] == nil, "compute ICB must return nil for render command");

    id<MTLLibrary> stubLib = [nvdDev newOfflineLibraryWithFunctions:@{ @"k": [NSData data] }
                                                             irKind:NVD_SHADER_IR_STUB];
    id<MTLFunction> stubFn = [stubLib newFunctionWithName:@"k"];
    NSError *err = nil;
    id<MTLComputePipelineState> cpso = [device newComputePipelineStateWithFunction:stubFn error:&err];
    CHECK(cpso != nil, "stub compute PSO");

    id<MTLBuffer> bufA = [device newBufferWithLength:256 options:MTLResourceStorageModeShared];
    id<MTLBuffer> bufB = [device newBufferWithLength:256 options:MTLResourceStorageModeShared];

    id<MTLIndirectComputeCommand> cc0 = [cICB indirectComputeCommandAtIndex:0];
    CHECK(cc0 != nil, "indirectComputeCommandAtIndex:0");
    [cc0 setComputePipelineState:cpso];
    [cc0 setKernelBuffer:bufA offset:0 atIndex:0];
    [cc0 setThreadgroupMemoryLength:128 atIndex:0];
    [cc0 setStageInRegion:MTLRegionMake2D(0, 0, 8, 8)];
    [cc0 concurrentDispatchThreadgroups:MTLSizeMake(2, 1, 1) threadsPerThreadgroup:MTLSizeMake(32, 1, 1)];

    id<MTLIndirectComputeCommand> cc1 = [cICB indirectComputeCommandAtIndex:1];
    [cc1 setComputePipelineState:cpso];
    [cc1 setKernelBuffer:bufB offset:16 atIndex:0];
    [cc1 setBarrier];
    [cc1 concurrentDispatchThreads:MTLSizeMake(64, 1, 1) threadsPerThreadgroup:MTLSizeMake(16, 1, 1)];

    /* Slot 2: encode then reset -> must NOT dispatch on replay */
    id<MTLIndirectComputeCommand> cc2 = [cICB indirectComputeCommandAtIndex:2];
    [cc2 setComputePipelineState:cpso];
    [cc2 concurrentDispatchThreadgroups:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(1, 1, 1)];
    [cc2 reset];

    /* Copy slot 0..1 to a second compute ICB via BlitCommandEncoder */
    id<MTLIndirectCommandBuffer> cICB2 =
        [device newIndirectCommandBufferWithDescriptor:cDesc maxCommandCount:4 options:MTLResourceStorageModeShared];
    CHECK(cICB2 != nil, "second compute ICB");

    id<MTLCommandQueue> queue = [device newCommandQueue];
    reset_records(nvdDev.backend);

    id<MTLCommandBuffer> cb = [queue commandBuffer];
    id<MTLComputeCommandEncoder> compEnc = [cb computeCommandEncoder];
    [compEnc executeCommandsInBuffer:cICB withRange:NSMakeRange(0, 4)];
    [compEnc endEncoding];

    /* Blit copy + optimize */
    id<MTLBlitCommandEncoder> blitEnc = [cb blitCommandEncoder];
    [blitEnc copyIndirectCommandBuffer:cICB sourceRange:NSMakeRange(0, 2) destination:cICB2 destinationIndex:1];
    [blitEnc optimizeIndirectCommandBuffer:cICB2 withRange:NSMakeRange(0, 4)];
    [blitEnc endEncoding];

    [cb commit];
    [cb waitUntilCompleted];
    CHECK(cb.status == MTLCommandBufferStatusCompleted, "compute ICB replay failed: %@", cb.error);

    nvd_mock_cmd_record_t crecs[32];
    size_t nCRecs = get_records(nvdDev.backend, crecs, 32);
    int compDispatches = 0, compBarriers = 0;
    for (size_t i = 0; i < nCRecs; i++) {
        if (crecs[i].type == NVD_CMD_COMPUTE_DISPATCH) compDispatches++;
        if (crecs[i].type == NVD_CMD_MEMORY_BARRIER) compBarriers++;
    }
    CHECK(compDispatches == 2 && compBarriers >= 1,
          "expected 2 compute dispatches + >=1 barrier from ICB (got %d dispatches, %d barriers)",
          compDispatches, compBarriers);

    /* Replay cICB2 using indirectBuffer range ({location=1, length=2}) */
    id<MTLBuffer> rangeBuf = [device newBufferWithLength:sizeof(MTLIndirectCommandBufferExecutionRange)
                                                 options:MTLResourceStorageModeShared];
    MTLIndirectCommandBufferExecutionRange execRange = MTLIndirectCommandBufferExecutionRangeMake(1, 2);
    memcpy(rangeBuf.contents, &execRange, sizeof(execRange));

    reset_records(nvdDev.backend);
    id<MTLCommandBuffer> cb2 = [queue commandBuffer];
    id<MTLComputeCommandEncoder> compEnc2 = [cb2 computeCommandEncoder];
    [compEnc2 executeCommandsInBuffer:cICB2 indirectBuffer:rangeBuf indirectBufferOffset:0];
    [compEnc2 endEncoding];
    id<MTLBlitCommandEncoder> resetBlit = [cb2 blitCommandEncoder];
    [resetBlit resetCommandsInBuffer:cICB2 withRange:NSMakeRange(0, 4)];
    [resetBlit endEncoding];
    [cb2 commit];
    [cb2 waitUntilCompleted];
    CHECK(cb2.status == MTLCommandBufferStatusCompleted, "indirect-range compute ICB replay failed");

    nCRecs = get_records(nvdDev.backend, crecs, 32);
    compDispatches = 0;
    for (size_t i = 0; i < nCRecs; i++) {
        if (crecs[i].type == NVD_CMD_COMPUTE_DISPATCH) compDispatches++;
    }
    CHECK(compDispatches == 2,
          "expected 2 compute dispatches from copied cICB2 (got %d)", compDispatches);

    /* Replaying cICB2 after resetCommandsInBuffer should emit 0 dispatches */
    reset_records(nvdDev.backend);
    id<MTLCommandBuffer> cb3 = [queue commandBuffer];
    id<MTLComputeCommandEncoder> compEnc3 = [cb3 computeCommandEncoder];
    [compEnc3 executeCommandsInBuffer:cICB2 withRange:NSMakeRange(0, 4)];
    [compEnc3 endEncoding];
    [cb3 commit];
    [cb3 waitUntilCompleted];
    nCRecs = get_records(nvdDev.backend, crecs, 32);
    compDispatches = 0;
    for (size_t i = 0; i < nCRecs; i++) {
        if (crecs[i].type == NVD_CMD_COMPUTE_DISPATCH) compDispatches++;
    }
    CHECK(compDispatches == 0, "reset ICB must emit 0 dispatches (got %d)", compDispatches);

    /* --- Render ICB (tested on offline RMAPI device with real SM75 graphics shaders) --- */
    MTLIndirectCommandBufferDescriptor *rDesc = [[MTLIndirectCommandBufferDescriptor alloc] init];
    rDesc.commandTypes = MTLIndirectCommandTypeDraw | MTLIndirectCommandTypeDrawIndexed;
    rDesc.inheritPipelineState = YES;
    rDesc.inheritBuffers = NO;
    rDesc.maxVertexBufferBindCount = 4;
    rDesc.maxFragmentBufferBindCount = 4;

    id<MTLIndirectCommandBuffer> rICB =
        [rmapiDevice newIndirectCommandBufferWithDescriptor:rDesc maxCommandCount:4 options:MTLResourceStorageModeShared];
    CHECK(rICB != nil && rICB.size == 4 && rICB.gpuResourceID._impl != 0, "render ICB creation");
    CHECK([rICB indirectComputeCommandAtIndex:0] == nil, "render ICB must return nil for compute command");

    const float verts[3][4] = { {0.0f, 0.5f, 0.0f, 1.0f}, {-0.5f, -0.5f, 0.0f, 1.0f}, {0.5f, -0.5f, 0.0f, 1.0f} };
    const float color[4] = { 1.0f, 0.0f, 0.0f, 1.0f };
    id<MTLBuffer> posBuf = [rmapiDevice newBufferWithBytes:verts length:sizeof(verts) options:MTLResourceStorageModeShared];
    id<MTLBuffer> colBuf = [rmapiDevice newBufferWithBytes:color length:sizeof(color) options:MTLResourceStorageModeShared];
    uint16_t indices[3] = { 0, 1, 2 };
    id<MTLBuffer> idxBuf = [rmapiDevice newBufferWithBytes:indices length:sizeof(indices) options:MTLResourceStorageModeShared];

    id<MTLIndirectRenderCommand> rc0 = [rICB indirectRenderCommandAtIndex:0];
    CHECK(rc0 != nil, "indirectRenderCommandAtIndex:0");
    [rc0 setVertexBuffer:posBuf offset:0 atIndex:0];
    [rc0 setFragmentBuffer:colBuf offset:0 atIndex:0];
    [rc0 setCullMode:MTLCullModeBack];
    [rc0 setFrontFacingWinding:MTLWindingCounterClockwise];
    [rc0 drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3 instanceCount:1 baseInstance:0];

    id<MTLIndirectRenderCommand> rc1 = [rICB indirectRenderCommandAtIndex:1];
    [rc1 setVertexBuffer:posBuf offset:0 atIndex:0];
    [rc1 setFragmentBuffer:colBuf offset:0 atIndex:0];
    [rc1 drawIndexedPrimitives:MTLPrimitiveTypeTriangle indexCount:3 indexType:MTLIndexTypeUInt16
                   indexBuffer:idxBuf indexBufferOffset:0 instanceCount:1 baseVertex:0 baseInstance:0];

    NSString *msl =
        @"#include <metal_stdlib>\n"
         "using namespace metal;\n"
         "vertex float4 vs(uint vid [[vertex_id]], device const float4 *pos [[buffer(0)]]) { return pos[vid]; }\n"
         "fragment float4 fs(constant float4 *col [[buffer(0)]]) { return col[0]; }\n";
    id<MTLLibrary> gfxLib = [rmapiDevice newLibraryWithSource:msl options:nil error:&err];
    CHECK(gfxLib != nil, "render MSL compile failed: %@", err);
    MTLRenderPipelineDescriptor *rpd = [[MTLRenderPipelineDescriptor alloc] init];
    rpd.vertexFunction = [gfxLib newFunctionWithName:@"vs"];
    rpd.fragmentFunction = [gfxLib newFunctionWithName:@"fs"];
    rpd.colorAttachments[0].pixelFormat = MTLPixelFormatRGBA8Unorm;
    id<MTLRenderPipelineState> rpso = [rmapiDevice newRenderPipelineStateWithDescriptor:rpd error:&err];
    CHECK(rpso != nil && rpso.gpuResourceID._impl != 0, "render PSO failed: %@", err);

    id<MTLBuffer> rtBuf = [rmapiDevice newBufferWithLength:256 * 16 options:MTLResourceStorageModeShared];
    MTLTextureDescriptor *rtDesc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
                                                                                      width:16 height:16 mipmapped:NO];
    rtDesc.usage = MTLTextureUsageRenderTarget;
    rtDesc.storageMode = MTLStorageModeShared;
    id<MTLTexture> rt = [rtBuf newTextureWithDescriptor:rtDesc offset:0 bytesPerRow:256];
    CHECK(rt != nil, "render target creation failed");

    MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
    pass.colorAttachments[0].texture = rt;
    pass.colorAttachments[0].loadAction = MTLLoadActionClear;
    pass.colorAttachments[0].storeAction = MTLStoreActionStore;

    id<MTLCommandQueue> rQueue = [rmapiDevice newCommandQueue];
    NVDMTLDevice *nvdRmapi = (NVDMTLDevice *)rmapiDevice;
    nvd_rmapi_stats_t rStatsBefore = {0}, rStatsAfter = {0};
    rmapi_get_stats(nvdRmapi.backend, &rStatsBefore);

    id<MTLCommandBuffer> rcb = [rQueue commandBuffer];
    id<MTLRenderCommandEncoder> renc = [rcb renderCommandEncoderWithDescriptor:pass];
    [renc setRenderPipelineState:rpso];
    [renc executeCommandsInBuffer:rICB withRange:NSMakeRange(0, 2)];
    [renc endEncoding];
    [rcb commit];
    [rcb waitUntilCompleted];
    CHECK(rcb.status == MTLCommandBufferStatusCompleted, "render ICB replay failed: %@", rcb.error);

    rmapi_get_stats(nvdRmapi.backend, &rStatsAfter);
    CHECK(rStatsAfter.submissions > rStatsBefore.submissions,
          "expected RMAPI C597 submission from render ICB replay");

    /* Also test render ICB indirectBuffer range execution */
    id<MTLBuffer> rRangeBuf = [rmapiDevice newBufferWithLength:sizeof(MTLIndirectCommandBufferExecutionRange)
                                                       options:MTLResourceStorageModeShared];
    MTLIndirectCommandBufferExecutionRange rRange = MTLIndirectCommandBufferExecutionRangeMake(0, 1);
    memcpy(rRangeBuf.contents, &rRange, sizeof(rRange));
    id<MTLCommandBuffer> rcb2 = [rQueue commandBuffer];
    id<MTLRenderCommandEncoder> renc2 = [rcb2 renderCommandEncoderWithDescriptor:pass];
    [renc2 setRenderPipelineState:rpso];
    [renc2 executeCommandsInBuffer:rICB indirectBuffer:rRangeBuf indirectBufferOffset:0];
    [renc2 endEncoding];
    [rcb2 commit];
    [rcb2 waitUntilCompleted];
    CHECK(rcb2.status == MTLCommandBufferStatusCompleted, "indirect-range render ICB replay failed: %@", rcb2.error);

    [rICB resetWithRange:NSMakeRange(0, 4)];
    puts("  PASS: MTLIndirectCommandBuffer (render & compute record, reset, copy, optimize, direct & indirect replay)");
    return EXIT_SUCCESS;
}

/* --------------------------------------------------------------------------
 * 4. Metal 3 Fast Resource Loading (MTLIOCommandQueue / Buffer / FileHandle)
 * -------------------------------------------------------------------------- */
static int test_fast_resource_loading(id<MTLDevice> device)
{
    NSString *tmpDir = [NSTemporaryDirectory() stringByAppendingPathComponent:
                        [NSString stringWithFormat:@"nvd-io-test-%d", getpid()]];
    NSError *err = nil;
    CHECK([[NSFileManager defaultManager] createDirectoryAtPath:tmpDir
                                  withIntermediateDirectories:YES
                                                   attributes:nil
                                                        error:&err],
          "mkdir temp dir: %@", err);

    /* Generate 10,000-byte deterministic payload (> 2 chunks of 4096 B) */
    const size_t payloadLen = 10000;
    uint8_t *payload = (uint8_t *)malloc(payloadLen);
    for (size_t i = 0; i < payloadLen; i++)
        payload[i] = (uint8_t)((i * 37 + (i >> 6) + 13) & 0xFF);

    NSString *rawPath = [tmpDir stringByAppendingPathComponent:@"raw.bin"];
    CHECK([[NSData dataWithBytes:payload length:payloadLen] writeToFile:rawPath atomically:YES],
          "write raw.bin");

    /* Create IO queues (serial & concurrent) */
    MTLIOCommandQueueDescriptor *qDesc = [[MTLIOCommandQueueDescriptor alloc] init];
    qDesc.type = MTLIOCommandQueueTypeSerial;
    qDesc.priority = MTLIOPriorityHigh;
    qDesc.maxCommandBufferCount = 16;
    qDesc.maxCommandsInFlight = 4;

    id<MTLIOCommandQueue> serialQ = [device newIOCommandQueueWithDescriptor:qDesc error:&err];
    CHECK(serialQ != nil && err == nil, "serial IO queue creation failed: %@", err);
    serialQ.label = @"SerialIOQueue";

    qDesc.type = MTLIOCommandQueueTypeConcurrent;
    qDesc.priority = MTLIOPriorityNormal;
    NVDTestScratchAllocator *scratchAlloc = [[NVDTestScratchAllocator alloc] init];
    scratchAlloc.device = device;
    qDesc.scratchBufferAllocator = scratchAlloc;
    id<MTLIOCommandQueue> concQ = [device newIOCommandQueueWithDescriptor:qDesc error:&err];
    CHECK(concQ != nil, "concurrent IO queue creation failed: %@", err);

    /* Error test: invalid/missing URL */
    NSURL *missingURL = [NSURL fileURLWithPath:[tmpDir stringByAppendingPathComponent:@"does_not_exist.bin"]];
    err = nil;
    CHECK([device newIOFileHandleWithURL:missingURL error:&err] == nil && err != nil &&
          [err.domain isEqualToString:MTLIOErrorDomain] && err.code == MTLIOErrorURLInvalid,
          "missing file must return MTLIOErrorURLInvalid");

    /* Raw handle (both macOS 14 newIOFileHandleWithURL: and deprecated macOS 13 newIOHandleWithURL:) */
    NSURL *rawURL = [NSURL fileURLWithPath:rawPath];
    id<MTLIOFileHandle> rawHandle = [device newIOFileHandleWithURL:rawURL error:&err];
    CHECK(rawHandle != nil, "newIOFileHandleWithURL failed: %@", err);
    rawHandle.label = @"RawFile";
    id<MTLIOFileHandle> rawHandleCompat = [device newIOHandleWithURL:rawURL error:&err];
    CHECK(rawHandleCompat != nil, "deprecated newIOHandleWithURL failed: %@", err);

    /* Test loadBytes + loadBuffer + loadTexture + copyStatusToBuffer + addBarrier + completedHandler */
    uint8_t bytesOut[256] = {0};
    id<MTLBuffer> dstBuf = [device newBufferWithLength:2048 options:MTLResourceStorageModeShared];
    id<MTLBuffer> statusBuf = [device newBufferWithLength:64 options:MTLResourceStorageModeShared];
    memset(statusBuf.contents, 0xAA, 64);

    MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
                                                                                  width:8 height:8 mipmapped:NO];
    id<MTLTexture> dstTex = [device newTextureWithDescriptor:td];

    __block BOOL handlerCalled = NO;
    __block MTLIOStatus handlerStatus = MTLIOStatusPending;

    id<MTLIOCommandBuffer> iocb = [concQ commandBuffer];
    [iocb pushDebugGroup:@"RawLoads"];
    [iocb loadBytes:bytesOut size:256 sourceHandle:rawHandle sourceHandleOffset:123];
    [iocb addBarrier];
    [iocb loadBuffer:dstBuf offset:64 size:1024 sourceHandle:rawHandleCompat sourceHandleOffset:500];
    [iocb loadTexture:dstTex slice:0 level:0 size:MTLSizeMake(8, 8, 1)
    sourceBytesPerRow:32 sourceBytesPerImage:256 destinationOrigin:MTLOriginMake(0, 0, 0)
         sourceHandle:rawHandle sourceHandleOffset:1024];
    [iocb copyStatusToBuffer:statusBuf offset:8];
    [iocb popDebugGroup];
    [iocb addCompletedHandler:^(id<MTLIOCommandBuffer> cb) {
        handlerCalled = YES;
        handlerStatus = cb.status;
    }];
    [iocb enqueue];
    [iocb commit];
    [concQ enqueueBarrier];
    [iocb waitUntilCompleted];

    CHECK(iocb.status == MTLIOStatusComplete && iocb.error == nil, "raw IO failed: %@", iocb.error);
    CHECK(handlerCalled && handlerStatus == MTLIOStatusComplete, "completedHandler not invoked");
    CHECK(memcmp(bytesOut, payload + 123, 256) == 0, "loadBytes data mismatch");
    CHECK(memcmp((uint8_t *)dstBuf.contents + 64, payload + 500, 1024) == 0, "loadBuffer data mismatch");
    uint8_t texPixels[256] = {0};
    [dstTex getBytes:texPixels bytesPerRow:32 fromRegion:MTLRegionMake2D(0, 0, 8, 8) mipmapLevel:0];
    CHECK(memcmp(texPixels, payload + 1024, 256) == 0, "loadTexture data mismatch");
    CHECK(scratchAlloc.allocCount >= 1 && scratchAlloc.lastMinSize == 256,
          "scratchBufferAllocator was not used for loadTexture");
    MTLIOStatus copiedStatus = MTLIOStatusPending;
    memcpy(&copiedStatus, (uint8_t *)statusBuf.contents + 8, sizeof(copiedStatus));
    CHECK(copiedStatus == MTLIOStatusComplete, "copyStatusToBuffer mismatch (got %ld)", (long)copiedStatus);

    /* Scratch allocator returning nil -> must cancel command buffer per Metal spec */
    scratchAlloc.failNext = YES;
    id<MTLIOCommandBuffer> nilScratchCB = [concQ commandBuffer];
    [nilScratchCB loadTexture:dstTex slice:0 level:0 size:MTLSizeMake(8, 8, 1)
            sourceBytesPerRow:32 sourceBytesPerImage:256 destinationOrigin:MTLOriginMake(0, 0, 0)
                 sourceHandle:rawHandle sourceHandleOffset:0];
    [nilScratchCB commit];
    [nilScratchCB waitUntilCompleted];
    CHECK(nilScratchCB.status == MTLIOStatusCancelled, "nil scratch buffer must cancel IO command buffer");
    scratchAlloc.failNext = NO;

    /* Test ALL 5 MTLIOCompressionMethod codecs via Apple's MTLIOCompressionContext
     * with cross-chunk random-access offsets (spanning chunk 0 -> chunk 1 -> chunk 2)! */
    const MTLIOCompressionMethod methods[] = {
        MTLIOCompressionMethodZlib,
        MTLIOCompressionMethodLZFSE,
        MTLIOCompressionMethodLZ4,
        MTLIOCompressionMethodLZMA,
        MTLIOCompressionMethodLZBitmap,
    };
    const char *methodNames[] = { "zlib", "lzfse", "lz4", "lzma", "lzbitmap" };
    for (size_t m = 0; m < sizeof(methods) / sizeof(methods[0]); m++) {
        NSString *cPath = [tmpDir stringByAppendingPathComponent:
                           [NSString stringWithFormat:@"pack_%s.bin", methodNames[m]]];
        MTLIOCompressionContext ctx = MTLIOCreateCompressionContext(cPath.fileSystemRepresentation, methods[m], 4096);
        CHECK(ctx != NULL, "MTLIOCreateCompressionContext(%s) failed", methodNames[m]);
        MTLIOCompressionContextAppendData(ctx, payload, payloadLen);
        CHECK(MTLIOFlushAndDestroyCompressionContext(ctx) == MTLIOCompressionStatusComplete,
              "MTLIOFlushAndDestroyCompressionContext(%s) failed", methodNames[m]);

        NSURL *cURL = [NSURL fileURLWithPath:cPath];
        id<MTLIOFileHandle> cHandle = (m % 2 == 0)
            ? [device newIOFileHandleWithURL:cURL compressionMethod:methods[m] error:&err]
            : [device newIOHandleWithURL:cURL compressionMethod:methods[m] error:&err];
        CHECK(cHandle != nil, "open compressed handle (%s) failed: %@", methodNames[m], err);

        /* Cross-chunk slice: offset 3000, size 5500 (spans chunks 0, 1, and 2!) */
        uint8_t decompOut[5500] = {0};
        id<MTLIOCommandBuffer> ccb = [serialQ commandBuffer];
        [ccb loadBytes:decompOut size:sizeof(decompOut) sourceHandle:cHandle sourceHandleOffset:3000];
        [ccb commit];
        [ccb waitUntilCompleted];
        CHECK(ccb.status == MTLIOStatusComplete,
              "compressed (%s) IO failed: %@", methodNames[m], ccb.error);
        CHECK(memcmp(decompOut, payload + 3000, sizeof(decompOut)) == 0,
              "compressed (%s) cross-chunk payload mismatch", methodNames[m]);
    }

    /* Also test raw libcompression stream (non-chunked) for LZ4 & LZFSE */
    {
        uint8_t *compBuf = (uint8_t *)malloc(payloadLen * 2);
        size_t compLen = compression_encode_buffer(compBuf, payloadLen * 2, payload, payloadLen, NULL, COMPRESSION_LZFSE);
        CHECK(compLen > 0, "compression_encode_buffer LZFSE");
        NSString *rawLzfsePath = [tmpDir stringByAppendingPathComponent:@"raw_lzfse.bin"];
        CHECK([[NSData dataWithBytes:compBuf length:compLen] writeToFile:rawLzfsePath atomically:YES], "write raw_lzfse");
        free(compBuf);

        id<MTLIOFileHandle> h = [device newIOFileHandleWithURL:[NSURL fileURLWithPath:rawLzfsePath]
                                             compressionMethod:MTLIOCompressionMethodLZFSE
                                                         error:&err];
        CHECK(h != nil, "raw LZFSE handle failed: %@", err);
        uint8_t out[1024] = {0};
        id<MTLIOCommandBuffer> ccb = [serialQ commandBuffer];
        [ccb loadBytes:out size:sizeof(out) sourceHandle:h sourceHandleOffset:4000];
        [ccb commit];
        [ccb waitUntilCompleted];
        CHECK(ccb.status == MTLIOStatusComplete && memcmp(out, payload + 4000, sizeof(out)) == 0,
              "raw LZFSE stream read failed");
    }

    /* Event synchronization: waitForEvent + signalEvent */
    {
        id<MTLSharedEvent> ev = [device newSharedEvent];
        uint8_t evOut[128] = {0};
        id<MTLIOCommandBuffer> evCB = [concQ commandBuffer];
        [evCB waitForEvent:ev value:1];
        [evCB loadBytes:evOut size:sizeof(evOut) sourceHandle:rawHandle sourceHandleOffset:0];
        [evCB signalEvent:ev value:2];
        [evCB commit];

        /* Signal value 1 from another thread and verify IO completes & signals 2 */
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(20 * NSEC_PER_MSEC)),
                       dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{
            ev.signaledValue = 1;
        });
        [evCB waitUntilCompleted];
        CHECK(evCB.status == MTLIOStatusComplete, "event-synced IO failed");
        CHECK(ev.signaledValue == 2, "IO signalEvent did not advance shared event to 2");
        CHECK(memcmp(evOut, payload, sizeof(evOut)) == 0, "event-synced IO data mismatch");
    }

    /* Cancellation while waiting on an unsignaled event */
    {
        id<MTLSharedEvent> neverEv = [device newSharedEvent];
        id<MTLIOCommandBuffer> cancelCB = [concQ commandBuffer];
        [cancelCB waitForEvent:neverEv value:99];
        [cancelCB loadBytes:bytesOut size:16 sourceHandle:rawHandle sourceHandleOffset:0];
        [cancelCB copyStatusToBuffer:statusBuf offset:0];
        [cancelCB commit];
        [cancelCB tryCancel];
        [cancelCB waitUntilCompleted];
        CHECK(cancelCB.status == MTLIOStatusCancelled,
              "tryCancel must yield MTLIOStatusCancelled (got %ld)", (long)cancelCB.status);
        MTLIOStatus st = MTLIOStatusPending;
        memcpy(&st, statusBuf.contents, sizeof(st));
        CHECK(st == MTLIOStatusCancelled, "copyStatusToBuffer on cancel mismatch");
    }

    /* Out-of-bounds read error handling */
    {
        id<MTLIOCommandBuffer> errCB = [serialQ commandBuffer];
        [errCB loadBytes:bytesOut size:128 sourceHandle:rawHandle sourceHandleOffset:payloadLen - 16];
        [errCB copyStatusToBuffer:statusBuf offset:0];
        [errCB commit];
        [errCB waitUntilCompleted];
        CHECK(errCB.status == MTLIOStatusError && errCB.error != nil,
              "OOB read must produce MTLIOStatusError");
        MTLIOStatus st = MTLIOStatusPending;
        memcpy(&st, statusBuf.contents, sizeof(st));
        CHECK(st == MTLIOStatusError, "copyStatusToBuffer on error mismatch");
    }

    free(payload);
    [[NSFileManager defaultManager] removeItemAtPath:tmpDir error:nil];

    puts("  PASS: Fast Resource Loading (raw, Zlib/LZFSE/LZ4/LZMA/LZBitmap, texture, scratch allocator, events, cancel, errors)");
    return EXIT_SUCCESS;
}

/* --------------------------------------------------------------------------
 * 5. MTLCounterSampleBuffer, GPU Timestamps & CommandBuffer Diagnostics
 * -------------------------------------------------------------------------- */
static int test_counters_and_diagnostics(id<MTLDevice> device)
{
    /* Counter sets discovery */
    NSArray<id<MTLCounterSet>> *sets = device.counterSets;
    CHECK(sets != nil && sets.count >= 1, "counterSets must be non-empty");
    id<MTLCounterSet> tsSet = nil;
    for (id<MTLCounterSet> cs in sets) {
        if ([cs.name isEqualToString:MTLCommonCounterSetTimestamp]) {
            tsSet = cs;
            break;
        }
    }
    CHECK(tsSet != nil && tsSet.counters.count >= 1 &&
          [tsSet.counters[0].name isEqualToString:MTLCommonCounterTimestamp],
          "timestamp counter set missing");

    /* CPU/GPU timestamp correlation */
    MTLTimestamp cpu1 = 0, gpu1 = 0, cpu2 = 0, gpu2 = 0;
    [device sampleTimestamps:&cpu1 gpuTimestamp:&gpu1];
    [device sampleTimestamps:&cpu2 gpuTimestamp:&gpu2];
    CHECK(cpu1 > 0 && gpu1 > 0 && cpu2 >= cpu1 && gpu2 >= gpu1,
          "timestamps must be positive monotonic nanoseconds");

    /* Invalid descriptor error test */
    NSError *err = nil;
    MTLCounterSampleBufferDescriptor *badDesc = [[MTLCounterSampleBufferDescriptor alloc] init];
    badDesc.counterSet = nil;
    badDesc.sampleCount = 4;
    CHECK([device newCounterSampleBufferWithDescriptor:badDesc error:&err] == nil &&
          err != nil && [err.domain isEqualToString:MTLCounterErrorDomain],
          "nil counterSet must error in MTLCounterErrorDomain");

    /* Shared counter sample buffer */
    MTLCounterSampleBufferDescriptor *sDesc = [[MTLCounterSampleBufferDescriptor alloc] init];
    sDesc.counterSet = tsSet;
    sDesc.sampleCount = 8;
    sDesc.storageMode = MTLStorageModeShared;
    sDesc.label = @"SharedTimestamps";
    id<MTLCounterSampleBuffer> sharedCSB = [device newCounterSampleBufferWithDescriptor:sDesc error:&err];
    CHECK(sharedCSB != nil && sharedCSB.sampleCount == 8 && [sharedCSB.label isEqualToString:@"SharedTimestamps"],
          "shared CSB creation failed: %@", err);

    /* Private counter sample buffer */
    sDesc.storageMode = MTLStorageModePrivate;
    sDesc.label = @"PrivateTimestamps";
    id<MTLCounterSampleBuffer> privCSB = [device newCounterSampleBufferWithDescriptor:sDesc error:&err];
    CHECK(privCSB != nil, "private CSB creation failed: %@", err);
    CHECK([privCSB resolveCounterRange:NSMakeRange(0, 2)] == nil,
          "resolveCounterRange: on Private CSB must return nil");

    /* Sample counters via blit/compute pass descriptors & explicit encoder calls */
    id<MTLCommandQueue> queue = [device newCommandQueue];
    MTLCommandBufferDescriptor *cbDesc = [[MTLCommandBufferDescriptor alloc] init];
    cbDesc.retainedReferences = YES;
    cbDesc.errorOptions = MTLCommandBufferErrorOptionEncoderExecutionStatus;

    id<MTLCommandBuffer> cb = [queue commandBufferWithDescriptor:cbDesc];
    CHECK(cb.errorOptions == MTLCommandBufferErrorOptionEncoderExecutionStatus, "errorOptions mismatch");
    CHECK(cb.logs != nil, "commandBuffer.logs must be non-nil");

    /* Blit pass with sampleBufferAttachments */
    MTLBlitPassDescriptor *bpd = [MTLBlitPassDescriptor blitPassDescriptor];
    bpd.sampleBufferAttachments[0].sampleBuffer = sharedCSB;
    bpd.sampleBufferAttachments[0].startOfEncoderSampleIndex = 0;
    bpd.sampleBufferAttachments[0].endOfEncoderSampleIndex = 1;
    id<MTLBlitCommandEncoder> blit = [cb blitCommandEncoderWithDescriptor:bpd];
    [blit sampleCountersInBuffer:sharedCSB atSampleIndex:2 withBarrier:YES];
    [blit sampleCountersInBuffer:privCSB atSampleIndex:0 withBarrier:YES];
    [blit endEncoding];

    /* Compute pass with sampleBufferAttachments */
    MTLComputePassDescriptor *cpd = [MTLComputePassDescriptor computePassDescriptor];
    cpd.sampleBufferAttachments[0].sampleBuffer = sharedCSB;
    cpd.sampleBufferAttachments[0].startOfEncoderSampleIndex = 3;
    cpd.sampleBufferAttachments[0].endOfEncoderSampleIndex = 4;
    id<MTLComputeCommandEncoder> comp = [cb computeCommandEncoderWithDescriptor:cpd];
    [comp sampleCountersInBuffer:privCSB atSampleIndex:1 withBarrier:YES];
    [comp endEncoding];

    /* Resolve Private CSB into an MTLBuffer via blit resolveCounters: */
    id<MTLBuffer> resolveBuf = [device newBufferWithLength:4 * sizeof(MTLCounterResultTimestamp)
                                                   options:MTLResourceStorageModeShared];
    id<MTLBlitCommandEncoder> rBlit = [cb blitCommandEncoder];
    [rBlit resolveCounters:privCSB inRange:NSMakeRange(0, 3) destinationBuffer:resolveBuf destinationOffset:0];
    [rBlit endEncoding];

    [cb commit];
    [cb waitUntilCompleted];
    CHECK(cb.status == MTLCommandBufferStatusCompleted, "counter sampling CB failed: %@", cb.error);

    /* Verify command buffer timing */
    CHECK(cb.kernelStartTime > 0.0 && cb.kernelEndTime >= cb.kernelStartTime,
          "invalid kernelStartTime=%f kernelEndTime=%f", cb.kernelStartTime, cb.kernelEndTime);
    CHECK(cb.GPUStartTime > 0.0 && cb.GPUEndTime >= cb.GPUStartTime,
          "invalid GPUStartTime=%f GPUEndTime=%f", cb.GPUStartTime, cb.GPUEndTime);

    /* Verify logs fast enumeration works cleanly */
    NSUInteger logCount = 0;
    for (id<MTLFunctionLog> log in cb.logs) { (void)log; logCount++; }
    (void)logCount;

    /* Resolve shared CSB */
    NSData *resolved = [sharedCSB resolveCounterRange:NSMakeRange(0, 8)];
    CHECK(resolved != nil && resolved.length == 8 * sizeof(MTLCounterResultTimestamp),
          "resolveCounterRange returned bad length");
    const MTLCounterResultTimestamp *ts = (const MTLCounterResultTimestamp *)resolved.bytes;
    CHECK(ts[0].timestamp != MTLCounterErrorValue && ts[0].timestamp > 0, "sample 0 missing");
    CHECK(ts[1].timestamp >= ts[0].timestamp, "sample 1 non-monotonic");
    CHECK(ts[2].timestamp >= ts[0].timestamp, "sample 2 non-monotonic");
    CHECK(ts[3].timestamp >= ts[0].timestamp, "sample 3 non-monotonic");
    CHECK(ts[4].timestamp >= ts[3].timestamp, "sample 4 non-monotonic");
    CHECK(ts[7].timestamp == MTLCounterErrorValue, "unsampled slot 7 must be MTLCounterErrorValue");

    /* Verify blit-resolved private CSB */
    const MTLCounterResultTimestamp *pts = (const MTLCounterResultTimestamp *)resolveBuf.contents;
    CHECK(pts[0].timestamp != MTLCounterErrorValue && pts[0].timestamp > 0, "private sample 0 missing");
    CHECK(pts[1].timestamp >= pts[0].timestamp, "private sample 1 non-monotonic");
    CHECK(pts[2].timestamp == MTLCounterErrorValue, "unsampled private slot 2 must be MTLCounterErrorValue");

    /* Verify MTLCommandBufferErrorOptionEncoderExecutionStatus populates encoder info on error */
    id<MTLCommandBuffer> errCB = [queue commandBufferWithDescriptor:cbDesc];
    id<MTLBlitCommandEncoder> badBlit = [errCB blitCommandEncoder];
    /* Force an encoding failure by passing an out-of-range counter index */
    [badBlit sampleCountersInBuffer:sharedCSB atSampleIndex:999 withBarrier:NO];
    [badBlit endEncoding];
    [errCB commit];
    [errCB waitUntilCompleted];
    CHECK(errCB.status == MTLCommandBufferStatusError && errCB.error != nil,
          "invalid counter index must fail command buffer");
    NSArray<id<MTLCommandBufferEncoderInfo>> *infos = errCB.error.userInfo[MTLCommandBufferEncoderInfoErrorKey];
    CHECK(infos != nil && infos.count >= 1 && infos.lastObject.errorState == MTLCommandEncoderErrorStateFaulted,
          "MTLCommandBufferEncoderInfoErrorKey missing or not Faulted");

    puts("  PASS: MTLCounterSampleBuffer, GPU timestamps & MTLCommandBufferDescriptor diagnostics");
    return EXIT_SUCCESS;
}

/* --------------------------------------------------------------------------
 * 6. MTLParallelRenderCommandEncoder (multi-threaded sub-encoders)
 * -------------------------------------------------------------------------- */
static int test_parallel_render_encoder(id<MTLDevice> device,
                                        fn_rmapi_get_stats_t rmapi_get_stats)
{
    NVDMTLDevice *nvdDev = (NVDMTLDevice *)device;
    NSError *err = nil;
    NSString *msl =
        @"#include <metal_stdlib>\n"
         "using namespace metal;\n"
         "vertex float4 vs(uint vid [[vertex_id]], device const float4 *pos [[buffer(0)]]) { return pos[vid]; }\n"
         "fragment float4 fs(constant float4 *col [[buffer(0)]]) { return col[0]; }\n";
    id<MTLLibrary> lib = [device newLibraryWithSource:msl options:nil error:&err];
    CHECK(lib != nil, "parallel render MSL failed: %@", err);

    MTLRenderPipelineDescriptor *rpd = [[MTLRenderPipelineDescriptor alloc] init];
    rpd.vertexFunction = [lib newFunctionWithName:@"vs"];
    rpd.fragmentFunction = [lib newFunctionWithName:@"fs"];
    rpd.colorAttachments[0].pixelFormat = MTLPixelFormatRGBA8Unorm;
    id<MTLRenderPipelineState> rpso = [device newRenderPipelineStateWithDescriptor:rpd error:&err];
    CHECK(rpso != nil, "parallel render PSO failed: %@", err);

    const float verts[3][4] = { {0.0f, 0.5f, 0.0f, 1.0f}, {-0.5f, -0.5f, 0.0f, 1.0f}, {0.5f, -0.5f, 0.0f, 1.0f} };
    const float color[4] = { 0.0f, 1.0f, 0.0f, 1.0f };
    id<MTLBuffer> posBuf = [device newBufferWithBytes:verts length:sizeof(verts) options:MTLResourceStorageModeShared];
    id<MTLBuffer> colBuf = [device newBufferWithBytes:color length:sizeof(color) options:MTLResourceStorageModeShared];

    id<MTLBuffer> rtBuf = [device newBufferWithLength:256 * 16 options:MTLResourceStorageModeShared];
    MTLTextureDescriptor *rtDesc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
                                                                                      width:16 height:16 mipmapped:NO];
    rtDesc.usage = MTLTextureUsageRenderTarget;
    rtDesc.storageMode = MTLStorageModeShared;
    id<MTLTexture> rt = [rtBuf newTextureWithDescriptor:rtDesc offset:0 bytesPerRow:256];
    CHECK(rt != nil, "parallel render target creation failed");

    MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
    pass.colorAttachments[0].texture = rt;
    pass.colorAttachments[0].loadAction = MTLLoadActionClear;
    pass.colorAttachments[0].clearColor = MTLClearColorMake(0.1, 0.2, 0.3, 1.0);
    pass.colorAttachments[0].storeAction = MTLStoreActionUnknown;

    id<MTLCommandQueue> queue = [device newCommandQueue];
    nvd_rmapi_stats_t before = {0}, after = {0};
    rmapi_get_stats(nvdDev.backend, &before);

    id<MTLCommandBuffer> cb = [queue commandBuffer];
    id<MTLParallelRenderCommandEncoder> parallel = [cb parallelRenderCommandEncoderWithDescriptor:pass];
    CHECK(parallel != nil && parallel.device == device, "parallelRenderCommandEncoderWithDescriptor failed");
    parallel.label = @"ParallelPass";
    [parallel pushDebugGroup:@"Workers"];

    /* Encode 3 sub-encoders concurrently across GCD worker threads */
    dispatch_group_t grp = dispatch_group_create();
    id<MTLRenderCommandEncoder> subEncoders[3];
    for (int i = 0; i < 3; i++) {
        subEncoders[i] = [parallel renderCommandEncoder];
        CHECK(subEncoders[i] != nil, "sub-encoder %d nil", i);
    }
    for (int i = 0; i < 3; i++) {
        id<MTLRenderCommandEncoder> sub = subEncoders[i];
        dispatch_group_async(grp, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{
            [sub setRenderPipelineState:rpso];
            [sub setVertexBuffer:posBuf offset:0 atIndex:0];
            [sub setFragmentBuffer:colBuf offset:0 atIndex:0];
            [sub drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
            [sub endEncoding];
        });
    }
    dispatch_group_wait(grp, DISPATCH_TIME_FOREVER);

    [parallel setColorStoreAction:MTLStoreActionStore atIndex:0];
    [parallel popDebugGroup];
    [parallel endEncoding];

    [cb commit];
    [cb waitUntilCompleted];
    CHECK(cb.status == MTLCommandBufferStatusCompleted, "parallel render CB failed: %@", cb.error);

    rmapi_get_stats(nvdDev.backend, &after);
    CHECK(after.submissions == before.submissions + 1,
          "parallel render must merge into 1 command-buffer submission");

    puts("  PASS: MTLParallelRenderCommandEncoder (3 concurrent sub-encoders merged into 1 C597 submission)");
    return EXIT_SUCCESS;
}

/* --------------------------------------------------------------------------
 * 7. MTLResidencySet (Metal 3.2 / macOS 15+)
 * -------------------------------------------------------------------------- */
static int test_residency_set(id<MTLDevice> device)
{
    NSError *err = nil;
    MTLResidencySetDescriptor *desc = [[MTLResidencySetDescriptor alloc] init];
    desc.label = @"TestResidencySet";
    desc.initialCapacity = 4;

    id<MTLResidencySet> rset = [device newResidencySetWithDescriptor:desc error:&err];
    CHECK(rset != nil && err == nil, "newResidencySetWithDescriptor failed: %@", err);
    CHECK(rset.device == device && [rset.label isEqualToString:@"TestResidencySet"], "metadata mismatch");
    CHECK(rset.allocationCount == 0 && rset.allocatedSize == 0, "initial counts must be 0");

    id<MTLBuffer> b1 = [device newBufferWithLength:4096 options:MTLResourceStorageModeShared];
    id<MTLBuffer> b2 = [device newBufferWithLength:8192 options:MTLResourceStorageModeShared];
    id<MTLBuffer> b3 = [device newBufferWithLength:16384 options:MTLResourceStorageModeShared];
    CHECK(b1 && b2 && b3, "residency test buffers");

    /* Stage b1 (uncommitted): allocationCount/containsAllocation reflect staged, allocatedSize stays 0 */
    [rset addAllocation:b1];
    CHECK(rset.allocationCount == 1, "staged count must be 1");
    CHECK([rset containsAllocation:b1] && ![rset containsAllocation:b2], "containsAllocation staged");
    CHECK(rset.allocatedSize == 0, "allocatedSize must stay 0 before commit (got %llu)",
          (unsigned long long)rset.allocatedSize);

    /* Commit b1 */
    [rset commit];
    CHECK(rset.allocatedSize == b1.allocatedSize, "allocatedSize after commit b1 mismatch");
    [rset requestResidency];

    /* Bulk add b2 & b3, then remove b1 before commit */
    id<MTLAllocation> batch[2] = { b2, b3 };
    [rset addAllocations:batch count:2];
    CHECK(rset.allocationCount == 3 && rset.allAllocations.count == 3, "staged bulk add");
    [rset removeAllocation:b1];
    CHECK(rset.allocationCount == 2 && ![rset containsAllocation:b1] && [rset containsAllocation:b3],
          "staged remove");
    /* Still uncommitted -> allocatedSize must still equal b1.allocatedSize */
    CHECK(rset.allocatedSize == b1.allocatedSize, "allocatedSize changed before commit");

    [rset commit];
    CHECK(rset.allocatedSize == b2.allocatedSize + b3.allocatedSize,
          "allocatedSize after commit b2+b3 mismatch");

    /* Wire into CommandQueue & CommandBuffer */
    id<MTLCommandQueue> queue = [device newCommandQueue];
    [queue addResidencySet:rset];
    id<MTLResidencySet> setArr[1] = { rset };
    [queue addResidencySets:setArr count:1];

    id<MTLCommandBuffer> cb = [queue commandBuffer];
    [cb useResidencySet:rset];
    [cb useResidencySets:setArr count:1];
    id<MTLBlitCommandEncoder> blit = [cb blitCommandEncoder];
    [blit fillBuffer:b2 range:NSMakeRange(0, 64) value:0x5A];
    [blit endEncoding];
    [cb commit];
    [cb waitUntilCompleted];
    CHECK(cb.status == MTLCommandBufferStatusCompleted, "residency CB failed");

    [queue removeResidencySet:rset];
    [queue removeResidencySets:setArr count:1];

    [rset removeAllAllocations];
    CHECK(rset.allocationCount == 0, "removeAllAllocations staged count");
    [rset commit];
    CHECK(rset.allocatedSize == 0, "allocatedSize after removeAllAllocations+commit");
    [rset endResidency];

    puts("  PASS: MTLResidencySet (uncommitted/committed lifecycle, queue & commandBuffer hooks)");
    return EXIT_SUCCESS;
}

int main(int argc, char **argv)
{
    @autoreleasepool {
        if (argc < 2) {
            fprintf(stderr, "usage: %s /path/to/NVDMetal.bundle/Contents/MacOS/NVDMetal\n", argv[0]);
            return EXIT_FAILURE;
        }

        void *handle = dlopen(argv[1], RTLD_NOW | RTLD_GLOBAL);
        CHECK(handle != NULL, "dlopen(%s) failed: %s", argv[1], dlerror());

        fn_get_records_t get_records = (fn_get_records_t)dlsym(handle, "nvd_mock_backend_get_records");
        fn_reset_records_t reset_records = (fn_reset_records_t)dlsym(handle, "nvd_mock_backend_reset_records");
        fn_rmapi_get_stats_t rmapi_get_stats = (fn_rmapi_get_stats_t)dlsym(handle, "nvd_rmapi_backend_get_stats");
        CHECK(get_records && reset_records && rmapi_get_stats, "missing backend symbols");

        Class deviceClass = NSClassFromString(@"NVDMTLDevice");
        CHECK(deviceClass != Nil, "NVDMTLDevice class not found");
        id<MTLDevice> device = [(id)deviceClass newOfflineMockDevice];
        id<MTLDevice> rmapiDevice = [(id)deviceClass newOfflineRmapiDevice];
        CHECK(device != nil && rmapiDevice != nil, "offline device creation failed");

        printf("Running Metal 3 / Metal 3.2 offline test suite on %s...\n", device.name.UTF8String);

        if (test_capabilities(device) != EXIT_SUCCESS) return EXIT_FAILURE;
        if (test_argument_encoder(device) != EXIT_SUCCESS) return EXIT_FAILURE;
        if (test_indirect_command_buffer(device, rmapiDevice, get_records, reset_records, rmapi_get_stats) != EXIT_SUCCESS)
            return EXIT_FAILURE;
        if (test_fast_resource_loading(device) != EXIT_SUCCESS) return EXIT_FAILURE;
        if (test_counters_and_diagnostics(device) != EXIT_SUCCESS) return EXIT_FAILURE;
        if (test_parallel_render_encoder(rmapiDevice, rmapi_get_stats) != EXIT_SUCCESS) return EXIT_FAILURE;
        if (test_residency_set(device) != EXIT_SUCCESS) return EXIT_FAILURE;

        CHECK([rmapiDevice supportsFamily:MTLGPUFamilyMetal3], "RMAPI device Metal3 family");
        CHECK(rmapiDevice.argumentBuffersSupport == MTLArgumentBuffersTier2, "RMAPI device Tier 2");
        puts("  PASS: Offline RMAPI device Metal 3 sanity checks");

        puts("ALL METAL 3 / METAL 3.2 TESTS PASSED!");
        return EXIT_SUCCESS;
    }
}
