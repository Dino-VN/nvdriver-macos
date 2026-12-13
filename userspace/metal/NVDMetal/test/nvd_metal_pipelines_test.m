/* SPDX-License-Identifier: MIT
 *
 * Offline verification for Metal 3 pipeline compilation, Geekbench 7 /
 * MPSNDArray specialization & linked functions (ndArrayConvolution2D with
 * 576 B/thread SLM + Turing QMD v2.2 & C5C0 SLM pushbuffer verification),
 * dynamic shared memory, binary archive cache hit/miss & FailOnBinaryArchiveMiss,
 * stitched libraries, pipeline reflection, visible function tables, dynamic
 * libraries, async pipeline factories, and MSL 3.2.
 *
 * Never opens IOKit or touches live GPU hardware; runs inside sandbox-exec.
 */

#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "nvd_metal_backend.h"
#include "nvd_pushbuf.h"
#include "nvd_rmapi_backend.h"
#include "nvd_turing_qmd.h"

#define CHECK(cond, fmt, ...)                                                   \
    do {                                                                        \
        if (!(cond)) {                                                          \
            fprintf(stderr, "FAIL [%s:%d]: " fmt "\n", __FILE__, __LINE__,      \
                    ##__VA_ARGS__);                                             \
            return 1;                                                           \
        }                                                                       \
    } while (0)

@protocol NVDTestFunction <MTLFunction>
- (NSData *)bitcodeData;
@end

@protocol NVDTestDevice <MTLDevice>
+ (instancetype)newOfflineRmapiDevice;
- (nvd_backend_t *)backend;
- (MTLLanguageVersion)maxLanguageVersion;
- (id<MTLLibrary>)newOfflineLibraryWithFunctions:(NSDictionary<NSString *, NSData *> *)functions
                                          irKind:(nvd_shader_ir_kind_t)irKind;
@end

@protocol NVDTestComputePSO <MTLComputePipelineState>
- (nvd_shader_t *)backendShader;
- (NSData *)sassData;
- (NSUInteger)sassSize;
- (uint32_t)gprCount;
- (uint32_t)instructionCount;
- (uint32_t)barrierCount;
- (uint32_t)bufferBindingMask;
- (uint32_t)scratchBytes;
- (uint32_t)smVersion;
@end

@protocol NVDTestVFT <MTLVisibleFunctionTable>
- (NSUInteger)functionCount;
- (uint64_t)functionIdAtIndex:(NSUInteger)index;
@end

@protocol NVDTestFunctionHandle <MTLFunctionHandle>
- (uint64_t)functionId;
@end

typedef void (*get_stats_fn)(const nvd_backend_t *, nvd_rmapi_stats_t *);
typedef size_t (*get_subs_fn)(const nvd_backend_t *, nvd_rmapi_submission_record_t *, size_t);
typedef bool (*qmd_build_fn)(const nvd_turing_qmd_desc_t *, nvd_turing_qmd_t *, char *, size_t);
typedef void (*qmd_decode_fn)(const nvd_turing_qmd_t *, nvd_turing_qmd_decoded_t *);
typedef nvd_pb_hdr_decoded_t (*pb_decode_fn)(uint32_t);

static get_stats_fn g_get_stats;
static get_subs_fn g_get_subs;
static qmd_build_fn g_qmd_build;
static qmd_decode_fn g_qmd_decode;
static pb_decode_fn g_pb_decode;

/* Minimal Apple metallib entry extractor (MTLB v1 header + TAG table) so we can
 * inspect MPSNDArray / MPSCore default.metallib entries cleanly in offline tests
 * even when running inside sandbox-exec. */
static NSData *
extractMetallibBitcode(NSData *mtlb, NSString *targetName)
{
    if (!mtlb || mtlb.length < 0x58)
        return nil;
    const uint8_t *b = (const uint8_t *)mtlb.bytes;
    if (memcmp(b, "MTLB", 4) != 0)
        return nil;

    uint64_t fnListOff = 0, fnListSize = 0, bcOff = 0;
    memcpy(&fnListOff, b + 0x18, 8);
    memcpy(&fnListSize, b + 0x20, 8);
    memcpy(&bcOff, b + 0x48, 8);
    if (fnListOff + 4 > mtlb.length || fnListOff + fnListSize > mtlb.length)
        return nil;

    size_t pos = (size_t)fnListOff;
    uint32_t entryCount = 0;
    memcpy(&entryCount, b + pos, 4);
    pos += 4;

    const char *want = targetName.UTF8String;
    for (uint32_t i = 0; i < entryCount && pos + 4 <= fnListOff + fnListSize; i++) {
        uint32_t recSize = 0;
        memcpy(&recSize, b + pos, 4);
        if (recSize < 4 || pos + recSize > fnListOff + fnListSize)
            break;
        size_t cur = pos + 4;
        size_t end = pos + recSize;
        const char *name = NULL;
        uint64_t entryBcOff = 0;
        uint64_t entryBcSize = 0;
        while (cur + 6 <= end) {
            char tag[5] = { (char)b[cur], (char)b[cur + 1], (char)b[cur + 2], (char)b[cur + 3], 0 };
            if (memcmp(tag, "ENDT", 4) == 0)
                break;
            uint16_t tlen = 0;
            memcpy(&tlen, b + cur + 4, 2);
            cur += 6;
            if (cur + tlen > end)
                break;
            if (memcmp(tag, "NAME", 4) == 0 && tlen > 0) {
                name = (const char *)(b + cur);
            } else if (memcmp(tag, "OFFT", 4) == 0 && tlen >= 24) {
                memcpy(&entryBcOff, b + cur + 16, 8);
            } else if (memcmp(tag, "MDSZ", 4) == 0 && tlen >= 8) {
                memcpy(&entryBcSize, b + cur, 8);
            }
            cur += tlen;
        }
        if (name && strcmp(name, want) == 0 && entryBcSize >= 4 &&
            bcOff + entryBcOff + entryBcSize <= mtlb.length) {
            return [NSData dataWithBytes:b + bcOff + entryBcOff length:(NSUInteger)entryBcSize];
        }
        pos = end;
    }
    return nil;
}

static int
test_qmd_slm_and_crs_encoding(void)
{
    nvd_turing_qmd_desc_t desc;
    memset(&desc, 0, sizeof(desc));
    desc.program_va = 0x100000ULL;
    desc.cb0_va = 0x200000ULL;
    desc.cb0_size = 256;
    desc.grid_dim[0] = 4; desc.grid_dim[1] = 1; desc.grid_dim[2] = 1;
    desc.block_dim[0] = 64; desc.block_dim[1] = 1; desc.block_dim[2] = 1;
    desc.register_count = 48;
    desc.shared_mem_bytes = 4096;
    desc.local_mem_low_bytes = 576;
    desc.local_mem_high_bytes = 32;
    desc.local_mem_crs_bytes = 100; /* must align up to 512 B (0x200) */
    desc.barrier_count = 2;

    nvd_turing_qmd_t qmd;
    char err[128] = {0};
    CHECK(g_qmd_build(&desc, &qmd, err, sizeof(err)), "qmd build failed: %s", err);

    nvd_turing_qmd_decoded_t dec;
    g_qmd_decode(&qmd, &dec);
    CHECK(dec.local_mem_low_bytes == 576, "expected SLM low 576, got %u", dec.local_mem_low_bytes);
    CHECK(dec.local_mem_high_bytes == 32, "expected SLM high 32, got %u", dec.local_mem_high_bytes);
    CHECK(dec.local_mem_crs_bytes == 512, "expected CRS aligned to 512, got %u", dec.local_mem_crs_bytes);
    CHECK(dec.shared_mem_bytes == 4096, "expected shared mem 4096, got %u", dec.shared_mem_bytes);

    /* Reject out-of-range CRS (> 1 MiB). */
    desc.local_mem_crs_bytes = (1U << 20) + 16U;
    CHECK(!g_qmd_build(&desc, &qmd, err, sizeof(err)), "oversized CRS should be rejected");
    puts("  PASS: Turing QMD v2.2 SLM low/high/CRS encoding & alignment");
    return 0;
}

static int
test_msl32_constants_and_dynamic_smem(id<NVDTestDevice> device)
{
    CHECK([device maxLanguageVersion] == MTLLanguageVersion3_2, "maxLanguageVersion != MSL 3.2");
    CHECK(device.supportsDynamicLibraries, "supportsDynamicLibraries should be YES");
    CHECK(device.supportsFunctionPointers, "supportsFunctionPointers should be YES");

    NSString *src =
        @"#include <metal_stdlib>\n"
         "using namespace metal;\n"
         "constant uint kScale [[function_constant(0)]];\n"
         "constant bool kAddBias [[function_constant(1)]];\n"
         "kernel void scale_dyn_smem(\n"
         "    device const float *inBuf [[buffer(0)]],\n"
         "    device float *outBuf [[buffer(1)]],\n"
         "    threadgroup float *scratch [[threadgroup(0)]],\n"
         "    uint tid [[thread_index_in_threadgroup]],\n"
         "    uint gid [[thread_position_in_grid]]) {\n"
         "    scratch[tid] = inBuf[gid] * float(kScale) + (kAddBias ? 1.0f : 0.0f);\n"
         "    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
         "    outBuf[gid] = scratch[tid];\n"
         "}\n";

    MTLCompileOptions *opts = [[MTLCompileOptions alloc] init];
    opts.languageVersion = MTLLanguageVersion3_2;
    NSError *err = nil;
    id<MTLLibrary> lib = [device newLibraryWithSource:src options:opts error:&err];
    CHECK(lib && !err, "MSL 3.2 compile failed: %s", err.localizedDescription.UTF8String);

    MTLFunctionConstantValues *fcv = [[MTLFunctionConstantValues alloc] init];
    uint32_t scale = 3;
    bool bias = true;
    [fcv setConstantValue:&scale type:MTLDataTypeUInt atIndex:0];
    [fcv setConstantValue:&bias type:MTLDataTypeBool withName:@"kAddBias"];

    id<MTLFunction> fn = [lib newFunctionWithName:@"scale_dyn_smem" constantValues:fcv error:&err];
    CHECK(fn && !err, "specialized function failed: %s", err.localizedDescription.UTF8String);

    MTLComputePipelineReflection *refl = nil;
    id<MTLComputePipelineState> pso = [device newComputePipelineStateWithFunction:fn
                                                                          options:MTLPipelineOptionBindingInfo | MTLPipelineOptionBufferTypeInfo
                                                                       reflection:&refl
                                                                            error:&err];
    CHECK(pso && !err, "specialized compute pipeline failed: %s", err.localizedDescription.UTF8String);
    CHECK(refl != nil && refl.bindings.count >= 3, "expected >=3 compute bindings, got %lu",
          (unsigned long)refl.bindings.count);

    BOOL sawBuf0 = NO, sawBuf1 = NO, sawTg0 = NO;
    for (id<MTLBinding> b in refl.bindings) {
        if (b.type == MTLBindingTypeBuffer && b.index == 0) sawBuf0 = YES;
        if (b.type == MTLBindingTypeBuffer && b.index == 1) sawBuf1 = YES;
        if (b.type == MTLBindingTypeThreadgroupMemory && b.index == 0) sawTg0 = YES;
    }
    CHECK(sawBuf0 && sawBuf1 && sawTg0, "missing expected reflected compute bindings (buf0=%d buf1=%d tg0=%d)",
          sawBuf0, sawBuf1, sawTg0);

    /* Dispatch with single-slot dynamic [[threadgroup(0)]] = 2048 B and verify QMD. */
    id<MTLBuffer> b0 = [device newBufferWithLength:256 options:MTLResourceStorageModeShared];
    id<MTLBuffer> b1 = [device newBufferWithLength:256 options:MTLResourceStorageModeShared];
    id<MTLCommandQueue> q = [device newCommandQueue];
    id<MTLCommandBuffer> cb = [q commandBuffer];
    id<MTLComputeCommandEncoder> enc = [cb computeCommandEncoder];
    [enc setComputePipelineState:pso];
    [enc setBuffer:b0 offset:0 atIndex:0];
    [enc setBuffer:b1 offset:0 atIndex:1];
    [enc setThreadgroupMemoryLength:2048 atIndex:0];
    [enc dispatchThreadgroups:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
    [enc endEncoding];
    [cb commit];
    [cb waitUntilCompleted];
    CHECK(cb.status == MTLCommandBufferStatusCompleted, "dynamic smem dispatch failed");

    nvd_rmapi_submission_record_t subs[NVD_RMAPI_MAX_SUBMISSIONS];
    size_t nsubs = g_get_subs(device.backend, subs, NVD_RMAPI_MAX_SUBMISSIONS);
    CHECK(nsubs >= 1 && subs[nsubs - 1].dispatch_count == 1, "missing dispatch record");
    nvd_turing_qmd_decoded_t dec;
    g_qmd_decode(&subs[nsubs - 1].dispatches[0].qmd, &dec);
    NSUInteger expectedSmem = pso.staticThreadgroupMemoryLength + 2048;
    NSUInteger expectedAligned = (expectedSmem + 255) & ~(NSUInteger)255;
    CHECK(dec.shared_mem_bytes == expectedAligned,
          "expected QMD shared_mem_bytes=%lu (static=%lu + dyn=2048), got %u",
          (unsigned long)expectedAligned, (unsigned long)pso.staticThreadgroupMemoryLength,
          dec.shared_mem_bytes);

    puts("  PASS: MSL 3.2, indexed+named function constants, compute reflection, and dynamic [[threadgroup(0)]] QMD");
    return 0;
}

static int
test_geekbench_mps_ndarray_conv2d(id<NVDTestDevice> device)
{
    NSString *ndaPath = @"/System/Library/Frameworks/MetalPerformanceShaders.framework/Versions/A/Frameworks/MPSNDArray.framework/Versions/A/Resources/default.metallib";
    NSString *corePath = @"/System/Library/Frameworks/MetalPerformanceShaders.framework/Versions/A/Frameworks/MPSCore.framework/Versions/A/Resources/default.metallib";
    NSData *ndaMtlb = [NSData dataWithContentsOfFile:ndaPath];
    NSData *coreMtlb = [NSData dataWithContentsOfFile:corePath];
    CHECK(ndaMtlb && coreMtlb, "system MPSNDArray/MPSCore default.metallib unavailable");

    NSData *conv2dBC = extractMetallibBitcode(ndaMtlb, @"ndArrayConvolution2D");
    NSData *readFBC = extractMetallibBitcode(coreMtlb, @"read_f");
    NSData *writeFBC = extractMetallibBitcode(coreMtlb, @"write_f");
    CHECK(conv2dBC && readFBC && writeFBC, "failed to extract ndArrayConvolution2D/read_f/write_f from system metallibs");

    /* Compile the MPSNDArray prefix/postfix visible wrapper ABI from MSL. */
    NSError *err = nil;
    NSString *ioSrc =
        @"#include <metal_stdlib>\nusing namespace metal;\n"
         "struct MPSNDArrayKernelParameters { uint dim[4]; uint stride[4]; uint pad[4]; ulong longStride[4]; };\n"
         "struct _MPSKernelInOut { device char* thread* buffers; ulong buffers_count; ulong tex2d_ptr; ulong tex2d_count; ulong tex2d_arr_ptr; ulong tex2d_arr_count; ulong tex_null; };\n"
         "struct ValueCoordSize { float val; uint4 coord; uint4 size; };\n"
         "extern \"C\" [[visible]] void mps_read_0(thread ValueCoordSize* out, thread const _MPSKernelInOut* io, constant MPSNDArrayKernelParameters* params, uint4 coord, uint4 size);\n"
         "extern \"C\" [[visible]] void mps_read_1(thread ValueCoordSize* out, thread const _MPSKernelInOut* io, constant MPSNDArrayKernelParameters* params, uint4 coord, uint4 size);\n"
         "extern \"C\" [[visible]] void mps_read_2(thread ValueCoordSize* out, thread const _MPSKernelInOut* io, constant MPSNDArrayKernelParameters* params, uint4 coord, uint4 size);\n"
         "extern \"C\" [[visible]] void mps_write_2(thread const _MPSKernelInOut* io, constant MPSNDArrayKernelParameters* params, thread const ValueCoordSize* vcs);\n"
         "extern \"C\" [[visible]] float prefixPrimary_f(thread const _MPSKernelInOut* io, constant MPSNDArrayKernelParameters* params, uint4 coord, uint refCount) { (void)refCount; ValueCoordSize vcs; mps_read_0(&vcs, io, params, coord, uint4(0)); return vcs.val; }\n"
         "extern \"C\" [[visible]] float prefixSecondary_f(thread const _MPSKernelInOut* io, constant MPSNDArrayKernelParameters* params, uint4 coord, uint refCount) { (void)refCount; ValueCoordSize vcs; mps_read_1(&vcs, io, params, coord, uint4(0)); return vcs.val; }\n"
         "extern \"C\" [[visible]] float prefixTertiary_f(thread const _MPSKernelInOut* io, constant MPSNDArrayKernelParameters* params, uint4 coord, uint refCount) { (void)refCount; ValueCoordSize vcs; mps_read_2(&vcs, io, params, coord, uint4(0)); return vcs.val; }\n"
         "extern \"C\" [[visible]] void postfixPrimary_f(thread const _MPSKernelInOut* io, constant MPSNDArrayKernelParameters* params, uint4 coord, uint refCount, float value) { (void)refCount; ValueCoordSize vcs; vcs.val = value; vcs.coord = coord; vcs.size = uint4(0); mps_write_2(io, params, &vcs); }\n";
    id<MTLLibrary> ioLib = [device newLibraryWithSource:ioSrc options:nil error:&err];
    CHECK(ioLib && !err, "MPSNDArray IO wrapper compile failed: %s", err.localizedDescription.UTF8String);

    id<MTLFunction> p0 = [ioLib newFunctionWithName:@"prefixPrimary_f"];
    id<MTLFunction> p1 = [ioLib newFunctionWithName:@"prefixSecondary_f"];
    id<MTLFunction> p2 = [ioLib newFunctionWithName:@"prefixTertiary_f"];
    id<MTLFunction> post = [ioLib newFunctionWithName:@"postfixPrimary_f"];
    CHECK(p0 && p1 && p2 && post, "missing prefix/postfix visible functions");

    /* Build offline library holding system ndArrayConvolution2D + read_f + write_f AIR. */
    id<MTLLibrary> mpsLib = [device newOfflineLibraryWithFunctions:@{
        @"ndArrayConvolution2D": conv2dBC,
        @"read_f": readFBC,
        @"write_f": writeFBC,
    } irKind:NVD_SHADER_IR_AIR];
    CHECK(mpsLib != nil, "offline MPS AIR library creation failed");

    /* Root function constants matching Geekbench 7 / userspace/air/tools/nir_smoke.rs. */
    MTLFunctionConstantValues *rootFC = [[MTLFunctionConstantValues alloc] init];
    uint32_t u0 = 0, u1 = 1, u2 = 2, u3 = 3, u4 = 4, u8 = 8, u16 = 16;
    uint8_t b0 = 0, b1 = 1;
    uint32_t dtypeF32 = 0x10000020U;
    uint16_t s0 = 0;
    [rootFC setConstantValue:&u1 type:MTLDataTypeUInt atIndex:0];
    [rootFC setConstantValue:&u1 type:MTLDataTypeUInt atIndex:1];
    [rootFC setConstantValue:&u1 type:MTLDataTypeUInt atIndex:2];
    [rootFC setConstantValue:&b0 type:MTLDataTypeBool atIndex:10];
    [rootFC setConstantValue:&u3 type:MTLDataTypeUInt atIndex:20];
    [rootFC setConstantValue:&u3 type:MTLDataTypeUInt atIndex:21];
    [rootFC setConstantValue:&u1 type:MTLDataTypeUInt atIndex:100];
    [rootFC setConstantValue:&u1 type:MTLDataTypeUInt atIndex:101];
    [rootFC setConstantValue:&u4 type:MTLDataTypeUInt atIndex:102];
    [rootFC setConstantValue:&u1 type:MTLDataTypeUInt atIndex:103];
    [rootFC setConstantValue:&u4 type:MTLDataTypeUInt atIndex:104];
    [rootFC setConstantValue:&u1 type:MTLDataTypeUInt atIndex:105];
    [rootFC setConstantValue:&u4 type:MTLDataTypeUInt atIndex:106];
    [rootFC setConstantValue:&u1 type:MTLDataTypeUInt atIndex:107];
    [rootFC setConstantValue:&u16 type:MTLDataTypeUInt atIndex:108];
    [rootFC setConstantValue:&u16 type:MTLDataTypeUInt atIndex:109];
    [rootFC setConstantValue:&u8 type:MTLDataTypeUInt atIndex:110];
    [rootFC setConstantValue:&b1 type:MTLDataTypeBool atIndex:111];
    [rootFC setConstantValue:&b1 type:MTLDataTypeBool atIndex:112];
    [rootFC setConstantValue:&b0 type:MTLDataTypeBool atIndex:113];
    [rootFC setConstantValue:&b0 type:MTLDataTypeBool atIndex:114];
    [rootFC setConstantValue:&u0 type:MTLDataTypeUInt atIndex:115];
    [rootFC setConstantValue:&u0 type:MTLDataTypeUInt atIndex:116];
    [rootFC setConstantValue:&u0 type:MTLDataTypeUInt atIndex:117];
    [rootFC setConstantValue:&u0 type:MTLDataTypeUInt atIndex:118];
    [rootFC setConstantValue:&b0 type:MTLDataTypeBool atIndex:119];
    [rootFC setConstantValue:&u0 type:MTLDataTypeUInt atIndex:120];
    [rootFC setConstantValue:&b0 type:MTLDataTypeBool atIndex:121];
    [rootFC setConstantValue:&u0 type:MTLDataTypeUInt atIndex:122];
    [rootFC setConstantValue:&b0 type:MTLDataTypeBool atIndex:124];

    id<MTLFunction> convFn = [mpsLib newFunctionWithName:@"ndArrayConvolution2D"
                                          constantValues:rootFC
                                                   error:&err];
    CHECK(convFn && !err, "ndArrayConvolution2D specialization failed: %s", err.localizedDescription.UTF8String);

    /* Specialize read_f -> mps_read_0/1/2 and write_f -> mps_write_2 with specializedName. */
    id<MTLFunction> readFns[3];
    for (uint32_t i = 0; i < 3; i++) {
        MTLFunctionConstantValues *rfcv = [[MTLFunctionConstantValues alloc] init];
        [rfcv setConstantValue:&i type:MTLDataTypeUInt atIndex:3];
        [rfcv setConstantValue:&dtypeF32 type:MTLDataTypeUInt atIndex:4];
        [rfcv setConstantValue:&b0 type:MTLDataTypeBool atIndex:7];
        [rfcv setConstantValue:&s0 type:MTLDataTypeUShort atIndex:14];
        [rfcv setConstantValue:&s0 type:MTLDataTypeUShort atIndex:15];
        MTLFunctionDescriptor *fd = [MTLFunctionDescriptor functionDescriptor];
        fd.name = @"read_f";
        fd.specializedName = [NSString stringWithFormat:@"mps_read_%u", i];
        fd.constantValues = rfcv;
        readFns[i] = [mpsLib newFunctionWithDescriptor:fd error:&err];
        CHECK(readFns[i] && !err, "mps_read_%u descriptor failed: %s", i, err.localizedDescription.UTF8String);
    }

    MTLFunctionConstantValues *wfcv = [[MTLFunctionConstantValues alloc] init];
    [wfcv setConstantValue:&u2 type:MTLDataTypeUInt atIndex:3];
    [wfcv setConstantValue:&dtypeF32 type:MTLDataTypeUInt atIndex:4];
    [wfcv setConstantValue:&b0 type:MTLDataTypeBool atIndex:7];
    [wfcv setConstantValue:&s0 type:MTLDataTypeUShort atIndex:14];
    [wfcv setConstantValue:&s0 type:MTLDataTypeUShort atIndex:15];
    [wfcv setConstantValue:&b0 type:MTLDataTypeBool atIndex:16];
    [wfcv setConstantValue:&b0 type:MTLDataTypeBool atIndex:17];
    MTLFunctionDescriptor *wfd = [MTLFunctionDescriptor functionDescriptor];
    wfd.name = @"write_f";
    wfd.specializedName = @"mps_write_2";
    wfd.constantValues = wfcv;
    id<MTLFunction> writeFn = [mpsLib newFunctionWithDescriptor:wfd error:&err];
    CHECK(writeFn && !err, "mps_write_2 descriptor failed: %s", err.localizedDescription.UTF8String);

    /* Exercise all four MTLLinkedFunctions buckets: functions, privateFunctions, binaryFunctions, groups. */
    MTLLinkedFunctions *lf = [[MTLLinkedFunctions alloc] init];
    lf.functions = @[p0, p1];
    lf.privateFunctions = @[p2, post];
    lf.binaryFunctions = @[readFns[0], readFns[1]];
    lf.groups = @{ @"mps_io": @[readFns[2], writeFn] };

    MTLComputePipelineDescriptor *cpd = [[MTLComputePipelineDescriptor alloc] init];
    cpd.label = @"Geekbench7_ndArrayConvolution2D";
    cpd.computeFunction = convFn;
    cpd.linkedFunctions = lf;

    MTLComputePipelineReflection *refl = nil;
    id<NVDTestComputePSO> pso = (id<NVDTestComputePSO>)[device newComputePipelineStateWithDescriptor:cpd
                                                                                             options:MTLPipelineOptionBindingInfo
                                                                                          reflection:&refl
                                                                                               error:&err];
    CHECK(pso && !err, "ndArrayConvolution2D compile failed: %s", err.localizedDescription.UTF8String);
    CHECK(pso.smVersion == 75 && pso.sassSize > 0 && pso.instructionCount > 0, "invalid SM75 SASS");
    CHECK(pso.barrierCount >= 1, "expected control barriers >= 1, got %u", pso.barrierCount);
    CHECK(pso.bufferBindingMask == ((1U << 0) | (1U << 23) | (1U << 29)),
          "unexpected bufferBindingMask=0x%x", pso.bufferBindingMask);
    CHECK(pso.scratchBytes == 576, "expected ndArrayConvolution2D scratch_bytes=576, got %u",
          pso.scratchBytes);
    CHECK(refl && refl.bindings.count > 0, "expected reflection bindings for ndArrayConvolution2D");

    /* Dispatch on offline RMAPI backend and verify Turing QMD SLM + C5C0 SLM pushbuffer methods. */
    id<MTLBuffer> buf0 = [device newBufferWithLength:4096 options:MTLResourceStorageModeShared];
    id<MTLBuffer> buf23 = [device newBufferWithLength:4096 options:MTLResourceStorageModeShared];
    id<MTLBuffer> buf29 = [device newBufferWithLength:4096 options:MTLResourceStorageModeShared];
    id<MTLCommandQueue> q = [device newCommandQueue];
    id<MTLCommandBuffer> cb = [q commandBuffer];
    id<MTLComputeCommandEncoder> enc = [cb computeCommandEncoder];
    [enc setComputePipelineState:pso];
    [enc setBuffer:buf0 offset:0 atIndex:0];
    [enc setBuffer:buf23 offset:0 atIndex:23];
    [enc setBuffer:buf29 offset:0 atIndex:29];
    [enc dispatchThreadgroups:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
    [enc endEncoding];
    [cb commit];
    [cb waitUntilCompleted];
    CHECK(cb.status == MTLCommandBufferStatusCompleted, "ndArrayConvolution2D offline dispatch failed: %s",
          cb.error.localizedDescription.UTF8String);

    nvd_rmapi_submission_record_t subs[NVD_RMAPI_MAX_SUBMISSIONS];
    size_t nsubs = g_get_subs(device.backend, subs, NVD_RMAPI_MAX_SUBMISSIONS);
    CHECK(nsubs >= 1, "expected submission record");
    const nvd_rmapi_submission_record_t *last = &subs[nsubs - 1];
    CHECK(last->dispatch_count == 1, "expected 1 dispatch");

    nvd_turing_qmd_decoded_t dec;
    g_qmd_decode(&last->dispatches[0].qmd, &dec);
    CHECK(dec.local_mem_low_bytes == 576,
          "QMD SHADER_LOCAL_MEMORY_LOW_SIZE expected 576, got %u", dec.local_mem_low_bytes);
    CHECK(dec.local_mem_high_bytes == 0, "expected SLM high 0, got %u", dec.local_mem_high_bytes);
    CHECK(dec.local_mem_crs_bytes == 0, "expected SLM CRS 0, got %u", dec.local_mem_crs_bytes);

    /* Verify C5C0 SET_SHADER_LOCAL_MEMORY_A/B (0x0790) & NON_THROTTLED_A/B/C (0x02E4) in pushbuf. */
    BOOL sawSlmAddr = NO, sawSlmNonThrottled = NO;
    uint64_t slmVa = 0, slmPerTpc = 0;
    uint32_t slmMaxSm = 0;
    for (size_t i = 0; i < last->pb_dword_count; ) {
        nvd_pb_hdr_decoded_t h = g_pb_decode(last->pb_dwords[i]);
        if (h.op == NVD_PB_OP_IMMD) {
            i += 1;
            continue;
        }
        if (h.subch == NVD_SUBCH_COMPUTE && h.method == 0x0790U && h.count_or_imm == 2 &&
            i + 2 < last->pb_dword_count) {
            slmVa = ((uint64_t)last->pb_dwords[i + 1] << 32) | (uint64_t)last->pb_dwords[i + 2];
            sawSlmAddr = YES;
        } else if (h.subch == NVD_SUBCH_COMPUTE && h.method == 0x02E4U && h.count_or_imm == 3 &&
                   i + 3 < last->pb_dword_count) {
            slmPerTpc = ((uint64_t)last->pb_dwords[i + 1] << 32) | (uint64_t)last->pb_dwords[i + 2];
            slmMaxSm = last->pb_dwords[i + 3];
            sawSlmNonThrottled = YES;
        }
        i += 1 + h.count_or_imm;
    }
    CHECK(sawSlmAddr && slmVa != 0, "missing C5C0 SET_SHADER_LOCAL_MEMORY_A/B in pushbuffer");
    CHECK(sawSlmNonThrottled && slmPerTpc == 0x120000ULL && slmMaxSm == 0xFFU,
          "unexpected C5C0 SET_SHADER_LOCAL_MEMORY_NON_THROTTLED (per_tpc=0x%llx max_sm=0x%x)",
          (unsigned long long)slmPerTpc, slmMaxSm);

    printf("  PASS: Geekbench 7 / MPSNDArray ndArrayConvolution2D compiled (%u B SASS, %u instrs, %u GPRs, %u B/thread SLM, QMD SLM=576, C5C0 per_tpc=0x%llx)\n",
           (unsigned)pso.sassSize, pso.instructionCount, pso.gprCount, pso.scratchBytes,
           (unsigned long long)slmPerTpc);
    return 0;
}

static int
test_binary_archive_cache_reuse_and_miss(id<NVDTestDevice> device)
{
    NSError *err = nil;
    NSString *src =
        @"#include <metal_stdlib>\nusing namespace metal;\n"
         "kernel void arch_add(device const float *a [[buffer(0)]], device float *b [[buffer(1)]], uint gid [[thread_position_in_grid]]) { b[gid] = a[gid] + 2.0f; }\n"
         "vertex float4 arch_vs(uint vid [[vertex_id]], constant float4 *pos [[buffer(0)]]) { return pos[vid]; }\n"
         "fragment float4 arch_fs(constant float4 *col [[buffer(0)]]) { return col[0]; }\n";
    id<MTLLibrary> lib = [device newLibraryWithSource:src options:nil error:&err];
    CHECK(lib && !err, "archive test library failed: %s", err.localizedDescription.UTF8String);

    MTLBinaryArchiveDescriptor *ad = [[MTLBinaryArchiveDescriptor alloc] init];
    id<MTLBinaryArchive> archive = [device newBinaryArchiveWithDescriptor:ad error:&err];
    CHECK(archive && !err, "empty binary archive failed");

    MTLComputePipelineDescriptor *cpd = [[MTLComputePipelineDescriptor alloc] init];
    cpd.computeFunction = [lib newFunctionWithName:@"arch_add"];
    cpd.binaryArchives = @[archive];

    /* 1. Compute miss with FailOnBinaryArchiveMiss MUST fail with MTLBinaryArchiveDomain. */
    id<MTLComputePipelineState> missC = [device newComputePipelineStateWithDescriptor:cpd
                                                                              options:MTLPipelineOptionFailOnBinaryArchiveMiss
                                                                           reflection:nil
                                                                                error:&err];
    CHECK(!missC && [err.domain isEqualToString:MTLBinaryArchiveDomain],
          "expected FailOnBinaryArchiveMiss failure for compute");

    MTLRenderPipelineDescriptor *rpd = [[MTLRenderPipelineDescriptor alloc] init];
    rpd.vertexFunction = [lib newFunctionWithName:@"arch_vs"];
    rpd.fragmentFunction = [lib newFunctionWithName:@"arch_fs"];
    rpd.colorAttachments[0].pixelFormat = MTLPixelFormatRGBA8Unorm;
    rpd.binaryArchives = @[archive];

    /* 2. Render miss with FailOnBinaryArchiveMiss MUST fail with MTLBinaryArchiveDomain. */
    err = nil;
    id<MTLRenderPipelineState> missR = [device newRenderPipelineStateWithDescriptor:rpd
                                                                            options:MTLPipelineOptionFailOnBinaryArchiveMiss
                                                                         reflection:nil
                                                                              error:&err];
    CHECK(!missR && [err.domain isEqualToString:MTLBinaryArchiveDomain],
          "expected FailOnBinaryArchiveMiss failure for render");

    /* 3. Populate archive, serialize to disk, reopen in a fresh archive instance. */
    err = nil;
    CHECK([archive addComputePipelineFunctionsWithDescriptor:cpd error:&err],
          "addComputePipelineFunctions failed: %s", err.localizedDescription.UTF8String);
    CHECK([archive addRenderPipelineFunctionsWithDescriptor:rpd error:&err],
          "addRenderPipelineFunctions failed: %s", err.localizedDescription.UTF8String);

    NSURL *url = [NSFileManager.defaultManager.temporaryDirectory
                  URLByAppendingPathComponent:[NSString stringWithFormat:@"nvd-arch-%@.bin", NSUUID.UUID.UUIDString]];
    @try {
        CHECK([archive serializeToURL:url error:&err], "serialize archive failed: %s", err.localizedDescription.UTF8String);
        ad.url = url;
        id<MTLBinaryArchive> reopened = [device newBinaryArchiveWithDescriptor:ad error:&err];
        CHECK(reopened && !err, "reopen archive failed: %s", err.localizedDescription.UTF8String);

        /* 4. Cache HIT on compute + render MUST skip AIR compilation (shaders_compiled unchanged). */
        nvd_rmapi_stats_t stBefore, stAfter;
        g_get_stats(device.backend, &stBefore);

        cpd.binaryArchives = @[reopened];
        MTLComputePipelineReflection *cRefl = nil;
        id<NVDTestComputePSO> hitC = (id<NVDTestComputePSO>)[device newComputePipelineStateWithDescriptor:cpd
                                                                                                  options:MTLPipelineOptionFailOnBinaryArchiveMiss | MTLPipelineOptionBindingInfo
                                                                                               reflection:&cRefl
                                                                                                    error:&err];
        CHECK(hitC && !err && hitC.sassSize > 0, "compute archive HIT failed: %s", err.localizedDescription.UTF8String);
        CHECK(cRefl && cRefl.bindings.count == 2, "expected compute reflection on archive HIT");

        rpd.binaryArchives = @[reopened];
        MTLRenderPipelineReflection *rRefl = nil;
        id<MTLRenderPipelineState> hitR = [device newRenderPipelineStateWithDescriptor:rpd
                                                                               options:MTLPipelineOptionFailOnBinaryArchiveMiss | MTLPipelineOptionBindingInfo
                                                                            reflection:&rRefl
                                                                                 error:&err];
        CHECK(hitR && !err, "render archive HIT failed: %s", err.localizedDescription.UTF8String);
        CHECK(rRefl && rRefl.vertexBindings.count >= 1 && rRefl.fragmentBindings.count >= 1,
              "expected render reflection on archive HIT (vs=%lu fs=%lu)",
              (unsigned long)rRefl.vertexBindings.count, (unsigned long)rRefl.fragmentBindings.count);

        g_get_stats(device.backend, &stAfter);
        CHECK(stAfter.shaders_compiled == stBefore.shaders_compiled,
              "expected 0 AIR recompilations on archive HIT (before=%llu after=%llu)",
              (unsigned long long)stBefore.shaders_compiled,
              (unsigned long long)stAfter.shaders_compiled);

        /* 5. Different function constant values MUST produce a distinct archive key. */
        NSString *constSrc =
            @"#include <metal_stdlib>\nusing namespace metal;\n"
             "constant uint kMul [[function_constant(0)]];\n"
             "kernel void arch_const(device uint *out [[buffer(0)]], uint gid [[thread_position_in_grid]]) { out[gid] = gid * kMul; }\n";
        id<MTLLibrary> cLib = [device newLibraryWithSource:constSrc options:nil error:&err];
        CHECK(cLib && !err, "const archive library failed");
        NSData *cBC = [(id<NVDTestFunction>)[cLib newFunctionWithName:@"arch_const"] bitcodeData];
        id<MTLLibrary> offCLib = [device newOfflineLibraryWithFunctions:@{ @"arch_const": cBC } irKind:NVD_SHADER_IR_AIR];
        uint32_t m3 = 3, m7 = 7;
        MTLFunctionConstantValues *fc3 = [MTLFunctionConstantValues new];
        [fc3 setConstantValue:&m3 type:MTLDataTypeUInt atIndex:0];
        MTLFunctionConstantValues *fc7 = [MTLFunctionConstantValues new];
        [fc7 setConstantValue:&m7 type:MTLDataTypeUInt atIndex:0];

        MTLComputePipelineDescriptor *cpd3 = [MTLComputePipelineDescriptor new];
        cpd3.computeFunction = [offCLib newFunctionWithName:@"arch_const" constantValues:fc3 error:&err];
        CHECK([reopened addComputePipelineFunctionsWithDescriptor:cpd3 error:&err], "archive const kMul=3 failed");
        cpd3.binaryArchives = @[reopened];
        CHECK([device newComputePipelineStateWithDescriptor:cpd3
                                                    options:MTLPipelineOptionFailOnBinaryArchiveMiss
                                                 reflection:nil
                                                      error:&err] != nil, "archive const kMul=3 HIT failed");

        MTLComputePipelineDescriptor *cpd7 = [MTLComputePipelineDescriptor new];
        cpd7.computeFunction = [offCLib newFunctionWithName:@"arch_const" constantValues:fc7 error:&err];
        cpd7.binaryArchives = @[reopened];
        err = nil;
        CHECK(![device newComputePipelineStateWithDescriptor:cpd7
                                                     options:MTLPipelineOptionFailOnBinaryArchiveMiss
                                                  reflection:nil
                                                       error:&err] &&
              [err.domain isEqualToString:MTLBinaryArchiveDomain],
              "archive const kMul=7 should MISS when only kMul=3 was cached");
    } @finally {
        [NSFileManager.defaultManager removeItemAtURL:url error:nil];
    }

    puts("  PASS: NVDMTLBinaryArchive v2 cache HIT (0 recompiles) & FailOnBinaryArchiveMiss (compute + render)");
    return 0;
}

static int
test_stitched_library_vft_dylib_and_async(id<NVDTestDevice> device)
{
    NSError *err = nil;
    NSString *src =
        @"#include <metal_stdlib>\nusing namespace metal;\n"
         "[[stitchable]] float stitch_add(float a, float b) { return a + b; }\n"
         "[[visible]] float vis_double(float x) { return x * 2.0f; }\n"
         "kernel void vft_kernel(device float *out [[buffer(0)]], uint gid [[thread_position_in_grid]]) { out[gid] = float(gid); }\n"
         "vertex float4 async_vs(uint vid [[vertex_id]]) { return float4(float(vid), 0, 0, 1); }\n"
         "fragment float4 async_fs() { return float4(1, 0, 0, 1); }\n";
    id<MTLLibrary> lib = [device newLibraryWithSource:src options:nil error:&err];
    CHECK(lib && !err, "stitched/vft source compile failed: %s", err.localizedDescription.UTF8String);

    /* 1. Stitched library (sync + async + archive miss/hit). */
    id<MTLFunction> addFn = [lib newFunctionWithName:@"stitch_add"];
    CHECK(addFn != nil, "missing stitch_add function");
    MTLFunctionStitchingInputNode *in0 = [[MTLFunctionStitchingInputNode alloc] initWithArgumentIndex:0];
    MTLFunctionStitchingInputNode *in1 = [[MTLFunctionStitchingInputNode alloc] initWithArgumentIndex:1];
    MTLFunctionStitchingFunctionNode *node = [[MTLFunctionStitchingFunctionNode alloc] initWithName:@"stitch_add"
                                                                                          arguments:@[in0, in1]
                                                                                controlDependencies:@[]];
    MTLFunctionStitchingGraph *graph = [[MTLFunctionStitchingGraph alloc] initWithFunctionName:@"stitched_sum"
                                                                                         nodes:@[node]
                                                                                    outputNode:node
                                                                                    attributes:@[]];
    MTLStitchedLibraryDescriptor *sld = [[MTLStitchedLibraryDescriptor alloc] init];
    sld.functionGraphs = @[graph];
    sld.functions = @[addFn];

    id<MTLLibrary> stitchedLib = [device newLibraryWithStitchedDescriptor:sld error:&err];
    CHECK(stitchedLib && !err, "newLibraryWithStitchedDescriptor failed: %s", err.localizedDescription.UTF8String);
    id<MTLFunction> stitchedFn = [stitchedLib newFunctionWithName:@"stitched_sum"];
    CHECK(stitchedFn != nil, "stitched_sum missing from stitched library");

    __block id<MTLLibrary> asyncStitched = nil;
    __block NSError *asyncErr = nil;
    [device newLibraryWithStitchedDescriptor:sld completionHandler:^(id<MTLLibrary> l, NSError *e) {
        asyncStitched = l;
        asyncErr = e;
    }];
    CHECK(asyncStitched && !asyncErr, "async stitched library failed");

    /* Stitched archive FailOnBinaryArchiveMiss -> fail, then addLibraryWithDescriptor -> succeed. */
    id<MTLBinaryArchive> sArch = [device newBinaryArchiveWithDescriptor:[MTLBinaryArchiveDescriptor new] error:&err];
    sld.binaryArchives = @[sArch];
    sld.options = MTLStitchedLibraryOptionFailOnBinaryArchiveMiss;
    CHECK(![device newLibraryWithStitchedDescriptor:sld error:&err], "stitched archive miss should fail");
    err = nil;
    CHECK([sArch addLibraryWithDescriptor:sld error:&err], "addLibraryWithDescriptor failed: %s", err.localizedDescription.UTF8String);
    CHECK([device newLibraryWithStitchedDescriptor:sld error:&err] != nil, "stitched archive hit failed: %s", err.localizedDescription.UTF8String);

    /* 1b. Offline NVDMTLFunction stitching (graph validation + fallback path). */
    NSData *addBC = [(id<NVDTestFunction>)addFn bitcodeData];
    CHECK(addBC.length > 4, "missing stitch_add bitcode");
    id<MTLLibrary> offLib = [device newOfflineLibraryWithFunctions:@{ @"stitch_add": addBC } irKind:NVD_SHADER_IR_AIR];
    id<MTLFunction> offAddFn = [offLib newFunctionWithName:@"stitch_add"];
    CHECK(offAddFn != nil, "offline visible function lookup failed");
    MTLStitchedLibraryDescriptor *offSld = [[MTLStitchedLibraryDescriptor alloc] init];
    offSld.functionGraphs = @[graph];
    offSld.functions = @[offAddFn];
    err = nil;
    id<MTLLibrary> offStitched = [device newLibraryWithStitchedDescriptor:offSld error:&err];
    CHECK(offStitched && !err, "offline stitched library failed: %s", err.localizedDescription.UTF8String);
    id<MTLFunction> offStitchedFn = [offStitched newFunctionWithName:@"stitched_sum"];
    CHECK(offStitchedFn && offStitchedFn.functionType == MTLFunctionTypeVisible,
          "offline stitched_sum should be MTLFunctionTypeVisible");

    /* Unknown function node in stitched graph must fail cleanly. */
    MTLFunctionStitchingFunctionNode *badNode =
        [[MTLFunctionStitchingFunctionNode alloc] initWithName:@"missing_fn" arguments:@[in0] controlDependencies:@[]];
    MTLFunctionStitchingGraph *badGraph =
        [[MTLFunctionStitchingGraph alloc] initWithFunctionName:@"bad_stitched" nodes:@[badNode] outputNode:badNode attributes:@[]];
    MTLStitchedLibraryDescriptor *badSld = [[MTLStitchedLibraryDescriptor alloc] init];
    badSld.functionGraphs = @[badGraph];
    badSld.functions = @[offAddFn];
    err = nil;
    CHECK(![device newLibraryWithStitchedDescriptor:badSld error:&err] && err != nil,
          "stitched graph with unknown node should fail");

    /* 2. Visible Function Table on both Compute & Render pipelines. */
    err = nil;
    id<MTLFunction> kfn = [lib newFunctionWithName:@"vft_kernel"];
    id<MTLFunction> vfn = [lib newFunctionWithName:@"vis_double"];
    id<MTLComputePipelineState> cpso = [device newComputePipelineStateWithFunction:kfn error:&err];
    CHECK(cpso && !err, "vft compute pipeline failed");

    id<NVDTestFunctionHandle> fh = (id<NVDTestFunctionHandle>)[cpso functionHandleWithFunction:vfn];
    CHECK(fh && [fh.name isEqualToString:@"vis_double"] && fh.functionId != 0, "invalid functionHandleWithFunction:");

    MTLVisibleFunctionTableDescriptor *vftd = [MTLVisibleFunctionTableDescriptor visibleFunctionTableDescriptor];
    vftd.functionCount = 4;
    id<NVDTestVFT> cvft = (id<NVDTestVFT>)[cpso newVisibleFunctionTableWithDescriptor:vftd];
    CHECK(cvft && cvft.gpuResourceID._impl != 0 && cvft.functionCount == 4, "compute VFT creation failed");
    [cvft setFunction:fh atIndex:0];
    id<MTLFunctionHandle> rangeHandles[2] = { fh, nil };
    [cvft setFunctions:rangeHandles withRange:NSMakeRange(1, 2)];
    CHECK([cvft functionIdAtIndex:0] == fh.functionId &&
          [cvft functionIdAtIndex:1] == fh.functionId &&
          [cvft functionIdAtIndex:2] == 0, "VFT slot mismatch");

    MTLRenderPipelineDescriptor *rpd = [[MTLRenderPipelineDescriptor alloc] init];
    rpd.vertexFunction = [lib newFunctionWithName:@"async_vs"];
    rpd.fragmentFunction = [lib newFunctionWithName:@"async_fs"];
    rpd.colorAttachments[0].pixelFormat = MTLPixelFormatRGBA8Unorm;

    __block id<MTLRenderPipelineState> asyncRpso = nil;
    __block MTLRenderPipelineReflection *asyncRrefl = nil;
    [device newRenderPipelineStateWithDescriptor:rpd
                                         options:MTLPipelineOptionBindingInfo
                               completionHandler:^(id<MTLRenderPipelineState> p, MTLRenderPipelineReflection *r, NSError *e) {
        asyncRpso = p;
        asyncRrefl = r;
        asyncErr = e;
    }];
    CHECK(asyncRpso && asyncRrefl && !asyncErr, "async render pipeline with reflection failed");
    id<MTLVisibleFunctionTable> rvft = [asyncRpso newVisibleFunctionTableWithDescriptor:vftd stage:MTLRenderStageFragment];
    CHECK(rvft && rvft.gpuResourceID._impl != 0, "render VFT creation failed");

    __block id<MTLComputePipelineState> asyncCpso = nil;
    __block MTLComputePipelineReflection *asyncCrefl = nil;
    [device newComputePipelineStateWithFunction:kfn
                                        options:MTLPipelineOptionBindingInfo
                              completionHandler:^(id<MTLComputePipelineState> p, MTLComputePipelineReflection *r, NSError *e) {
        asyncCpso = p;
        asyncCrefl = r;
        asyncErr = e;
    }];
    CHECK(asyncCpso && asyncCrefl && !asyncErr, "async compute pipeline with reflection failed");

    /* 3. Dynamic Library creation, serialization, and reload via URL. */
    id<MTLDynamicLibrary> dylib = [device newDynamicLibrary:lib error:&err];
    CHECK(dylib && !err && dylib.device == device && dylib.installName.length > 0,
          "newDynamicLibrary failed: %s", err.localizedDescription.UTF8String);
    NSURL *durl = [NSFileManager.defaultManager.temporaryDirectory
                   URLByAppendingPathComponent:[NSString stringWithFormat:@"nvd-dylib-%@.metallib", NSUUID.UUID.UUIDString]];
    @try {
        CHECK([dylib serializeToURL:durl error:&err], "dylib serialize failed: %s", err.localizedDescription.UTF8String);
        id<MTLDynamicLibrary> loaded = [device newDynamicLibraryWithURL:durl error:&err];
        CHECK(loaded && !err && loaded.device == device && loaded.installName.length > 0,
              "newDynamicLibraryWithURL failed: %s", err.localizedDescription.UTF8String);
        NSURL *badUrl = [NSURL URLWithString:@"https://example.invalid/bad.metallib"];
        err = nil;
        CHECK(![device newDynamicLibraryWithURL:badUrl error:&err] &&
              [err.domain isEqualToString:MTLDynamicLibraryDomain],
              "invalid dynamic library URL should fail");
    } @finally {
        [NSFileManager.defaultManager removeItemAtURL:durl error:nil];
    }

    puts("  PASS: MTLStitchedLibraryDescriptor, MTLVisibleFunctionTable, MTLDynamicLibrary, and async pipeline factories");
    return 0;
}

int
main(int argc, char **argv)
{
    if (argc != 2) {
        fprintf(stderr, "Usage: %s /path/to/NVDMetal.bundle/Contents/MacOS/NVDMetal\n", argv[0]);
        return 2;
    }
    @autoreleasepool {
        void *bundle = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
        if (!bundle) {
            fprintf(stderr, "FAIL: dlopen: %s\n", dlerror());
            return 1;
        }
        Class devCls = NSClassFromString(@"NVDMTLDevice");
        g_get_stats = dlsym(bundle, "nvd_rmapi_backend_get_stats");
        g_get_subs = dlsym(bundle, "nvd_rmapi_backend_get_submissions");
        g_qmd_build = dlsym(bundle, "nvd_turing_qmd_build");
        g_qmd_decode = dlsym(bundle, "nvd_turing_qmd_decode");
        g_pb_decode = dlsym(bundle, "nvd_pb_hdr_decode");
        CHECK(devCls && g_get_stats && g_get_subs && g_qmd_build && g_qmd_decode && g_pb_decode,
              "missing NVDMetal symbols in bundle");

        id<NVDTestDevice> device = [(id)devCls newOfflineRmapiDevice];
        CHECK(device != nil, "failed to create offline RMAPI device");

        if (test_qmd_slm_and_crs_encoding() != 0) return 1;
        if (test_msl32_constants_and_dynamic_smem(device) != 0) return 1;
        if (test_geekbench_mps_ndarray_conv2d(device) != 0) return 1;
        if (test_binary_archive_cache_reuse_and_miss(device) != 0) return 1;
        if (test_stitched_library_vft_dylib_and_async(device) != 0) return 1;

        puts("ALL METAL 3 PIPELINE TESTS PASSED");
    }
    return 0;
}
