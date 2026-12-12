/* SPDX-License-Identifier: MIT
 * Explicit native Metal probe. --live and --memory-only open NVDCore;
 * --offline uses the RM mock and never tests GPU arithmetic.
 */
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

#include <dlfcn.h>
#include <math.h>
#include <stdio.h>
#include <string.h>
#include "nvd_rmapi_backend.h"

@protocol NVDComputeDevice <MTLDevice>
+ (instancetype)newOfflineRmapiDevice;
- (instancetype)initWithBackend:(nvd_backend_t *)backend ownsBackend:(BOOL)owns;
- (nvd_backend_t *)backend;
@end

@protocol NVDComputePipeline <MTLComputePipelineState>
- (nvd_shader_t *)backendShader;
- (NSData *)sassData;
@end

static int
check_completed(id<MTLCommandBuffer> command)
{
    if (!command) {
        fprintf(stderr, "FAIL: command buffer allocation failed\n");
        return 1;
    }
    [command commit];
    [command waitUntilCompleted];
    if (command.status != MTLCommandBufferStatusCompleted) {
        fprintf(stderr, "FAIL: command status=%lu, %s\n", (unsigned long)command.status,
                command.error.localizedDescription.UTF8String ?: "no error detail");
        return 1;
    }
    return 0;
}

int
main(int argc, char **argv)
{
    if (argc != 3 || (strcmp(argv[1], "--offline") && strcmp(argv[1], "--live") && strcmp(argv[1], "--memory-only"))) {
        fprintf(stderr, "Usage: %s --offline|--memory-only|--live /path/to/NVDMetal.bundle/Contents/MacOS/NVDMetal\n"
                        "--memory-only opens NVDCore and verifies VASpace/memory without command submission.\n"
                        "--live also submits compute/copy work to the GPU.\n", argv[0]);
        return 2;
    }
    @autoreleasepool {
        const BOOL live = strcmp(argv[1], "--offline") != 0;
        const BOOL memoryOnly = strcmp(argv[1], "--memory-only") == 0;
        void *bundle = dlopen(argv[2], RTLD_NOW | RTLD_LOCAL);
        if (!bundle) {
            fprintf(stderr, "FAIL: %s\n", dlerror());
            return 1;
        }
        Class deviceClass = NSClassFromString(@"NVDMTLDevice");
        nvd_backend_t *(*createLive)(void) = dlsym(bundle, "nvd_rmapi_backend_create_live");
        void (*getStats)(const nvd_backend_t *, nvd_rmapi_stats_t *) =
            dlsym(bundle, "nvd_rmapi_backend_get_stats");
        const char *(*lastError)(void) = dlsym(bundle, "nvd_rmapi_backend_last_error");
        uint64_t (*shaderVA)(const nvd_backend_t *, const nvd_shader_t *) =
            dlsym(bundle, "nvd_rmapi_backend_shader_gpu_va");
        const void *(*vaToCpu)(const nvd_backend_t *, uint64_t, size_t) =
            dlsym(bundle, "nvd_rmapi_backend_gpu_va_to_cpu");
        if (!deviceClass || !createLive || !getStats || !lastError || !shaderVA || !vaToCpu) {
            fprintf(stderr, "FAIL: missing NVDMetal entry points\n");
            return 1;
        }
        // Directly instantiate our device. Do not enumerate other installed GPU drivers.
        id<NVDComputeDevice> device = live
            ? [[deviceClass alloc] initWithBackend:createLive() ownsBackend:YES]
            : [(id)deviceClass newOfflineRmapiDevice];
        if (!device) {
            fprintf(stderr, "FAIL: NVDMetal device initialization: %s\n", lastError());
            return 1;
        }
        printf("Mode: %s; device: %s\n", live ? "LIVE GPU" : "OFFLINE RM mock", device.name.UTF8String);
        NSString *source =
            @"#include <metal_stdlib>\nusing namespace metal;\n"
             "kernel void nvd_vec_add(device const float *a [[buffer(0)]],\n"
             "device const float *b [[buffer(1)]], device float *out [[buffer(2)]],\n"
             "uint gid [[thread_position_in_grid]]) { out[gid] = a[gid] + b[gid]; }\n";
        NSError *error = nil;
        id<MTLLibrary> library = [device newLibraryWithSource:source options:nil error:&error];
        id<MTLFunction> function = [library newFunctionWithName:@"nvd_vec_add"];
        id<MTLComputePipelineState> pipeline = function
            ? [device newComputePipelineStateWithFunction:function error:&error] : nil;
        if (!pipeline) {
            fprintf(stderr, "FAIL: AIR/SM75 compilation: %s\n", error.localizedDescription.UTF8String ?: "missing function");
            return 1;
        }
        enum { kElements = 256, kBytes = kElements * sizeof(float) };
        id<MTLBuffer> a = [device newBufferWithLength:kBytes options:MTLResourceStorageModeShared];
        id<MTLBuffer> b = [device newBufferWithLength:kBytes options:MTLResourceStorageModeShared];
        id<MTLBuffer> out = [device newBufferWithLength:kBytes options:MTLResourceStorageModeShared];
        id<MTLBuffer> copy = [device newBufferWithLength:kBytes options:MTLResourceStorageModeShared];
        id<MTLBuffer> fill = [device newBufferWithLength:64 options:MTLResourceStorageModeShared];
        if (!a.contents || !b.contents || !out.contents || !copy.contents || !fill.contents) {
            fprintf(stderr, "FAIL: shared buffer mapping\n");
            return 1;
        }
        const uint64_t addresses[] = {a.gpuAddress, b.gpuAddress, out.gpuAddress, copy.gpuAddress, fill.gpuAddress};
        for (unsigned i = 0; i < 5; i++) {
            if (!addresses[i] || addresses[i] >= (1ULL << 40) || (addresses[i] & 0xfff)) {
                fprintf(stderr, "FAIL: invalid GPU buffer address 0x%llx\n", (unsigned long long)addresses[i]);
                return 1;
            }
            for (unsigned j = 0; j < i; j++) {
                if (addresses[i] == addresses[j]) {
                    fprintf(stderr, "FAIL: duplicate GPU buffer address\n");
                    return 1;
                }
            }
        }
        for (unsigned i = 0; i < kElements; i++) {
            ((float *)a.contents)[i] = (float)i * 0.5f;
            ((float *)b.contents)[i] = 1000.0f - (float)i * 0.25f;
            ((float *)out.contents)[i] = NAN;
        }
        NSData *sass = [(id<NVDComputePipeline>)pipeline sassData];
        const uint64_t programVA = shaderVA(device.backend, [(id<NVDComputePipeline>)pipeline backendShader]);
        const void *uploaded = vaToCpu(device.backend, programVA, sass.length);
        if (!sass.length || !uploaded || memcmp(uploaded, sass.bytes, sass.length)) {
            fprintf(stderr, "FAIL: uploaded shader readback differs\n");
            return 1;
        }
        if (memoryOnly) {
            nvd_rmapi_stats_t stats;
            getStats(device.backend, &stats);
            if (stats.queues_created || stats.submissions || stats.completed_submissions) {
                fprintf(stderr, "FAIL: memory-only probe unexpectedly submitted work\n");
                return 1;
            }
            printf("PASS: live VASpace, shader upload/readback and %llu shared buffer mappings; compute NOT submitted\n",
                   (unsigned long long)stats.buffers_allocated);
            return 0;
        }
        id<MTLCommandQueue> queue = [device newCommandQueue];
        if (!queue) {
            fprintf(stderr, "FAIL: queue initialization: %s\n", lastError());
            return 1;
        }
        id<MTLCommandBuffer> command = [queue commandBuffer];
        id<MTLComputeCommandEncoder> encoder = [command computeCommandEncoder];
        if (!encoder) {
            fprintf(stderr, "FAIL: compute encoder\n");
            return 1;
        }
        [encoder setComputePipelineState:pipeline];
        [encoder setBuffer:a offset:0 atIndex:0];
        [encoder setBuffer:b offset:0 atIndex:1];
        [encoder setBuffer:out offset:0 atIndex:2];
        [encoder dispatchThreadgroups:MTLSizeMake(4, 1, 1) threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
        [encoder endEncoding];
        if (check_completed(command))
            return 1;
        if (live) {
            for (unsigned i = 0; i < kElements; i++) {
                const float actual = ((float *)out.contents)[i];
                const float expected = ((float *)a.contents)[i] + ((float *)b.contents)[i];
                if (!isfinite(actual) || actual != expected) {
                    fprintf(stderr, "FAIL: GPU result[%u]=%g, expected %g\n", i, actual, expected);
                    return 1;
                }
            }
        }
        // A separate command buffer completes compute before copy-engine readback.
        command = [queue commandBuffer];
        id<MTLBlitCommandEncoder> blit = [command blitCommandEncoder];
        if (!blit) {
            fprintf(stderr, "FAIL: blit encoder\n");
            return 1;
        }
        [blit copyFromBuffer:out sourceOffset:0 toBuffer:copy destinationOffset:0 size:kBytes];
        [blit fillBuffer:fill range:NSMakeRange(0, 64) value:0x5a];
        [blit endEncoding];
        if (check_completed(command))
            return 1;
        if (memcmp(out.contents, copy.contents, kBytes)) {
            fprintf(stderr, "FAIL: copy readback differs\n");
            return 1;
        }
        for (unsigned i = 0; i < 64; i++) {
            if (((uint8_t *)fill.contents)[i] != 0x5a) {
                fprintf(stderr, "FAIL: fill readback at %u\n", i);
                return 1;
            }
        }
        nvd_rmapi_stats_t stats;
        getStats(device.backend, &stats);
        printf("Completed: %llu submissions; token=0x%x; timeouts=%llu\n",
               (unsigned long long)stats.completed_submissions, stats.last_work_submit_token,
               (unsigned long long)stats.completion_timeouts);
        puts(live ? "PASS: 256 GPU vector sums and copy/fill readbacks verified"
                  : "PASS: offline shader/command encoding and mock copy/fill; GPU arithmetic NOT tested");
        // Keep the bundle loaded until ARC has released every plugin object.
    }
    return 0;
}
