/* SPDX-License-Identifier: MIT */
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <dlfcn.h>
#include <stdio.h>
#include <string.h>
#include "nvd_air_compiler.h"

@protocol NVDGraphicsCompilerDevice <MTLDevice>
+ (instancetype)newOfflineRmapiDevice;
@end
@protocol NVDGraphicsFunction <MTLFunction>
- (NSData *)bitcodeData;
@end

int main(int argc, char **argv) {
    if (argc != 2) return 2;
    @autoreleasepool {
        void *bundle = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
        if (!bundle) { fprintf(stderr, "%s\n", dlerror()); return 1; }
        BOOL (*compile)(const uint8_t *, size_t, const char *, uint32_t, nvd_air_graphics_result_t *, char *, size_t) =
            dlsym(bundle, "nvd_air_compile_graphics_sm75");
        void (*destroy)(nvd_air_compile_result_t *) = dlsym(bundle, "nvd_air_compile_result_free");
        Class cls = NSClassFromString(@"NVDMTLDevice");
        if (!compile || !destroy || !cls) return 1;
        id<NVDGraphicsCompilerDevice> device = [(id)cls newOfflineRmapiDevice];
        NSError *error = nil;
        id<MTLLibrary> lib = [device newLibraryWithSource:
            @"#include <metal_stdlib>\nusing namespace metal;\n"
             "vertex float4 nvd_vertex(uint vid [[vertex_id]], device const float4 *positions [[buffer(0)]]) { return positions[vid]; }\n"
             "fragment float4 nvd_fragment() { return float4(1.0, 0.25, 0.5, 1.0); }\n"
             options:nil error:&error];
        if (!lib) { fprintf(stderr, "FAIL: MSL: %s\n", error.localizedDescription.UTF8String); return 1; }
        const char *names[] = {"nvd_vertex", "nvd_fragment"};
        for (unsigned i = 0; i < 2; i++) {
            id<NVDGraphicsFunction> fn = (id)[lib newFunctionWithName:@(names[i])];
            if (!fn || fn.functionType != (i ? MTLFunctionTypeFragment : MTLFunctionTypeVertex)) {
                fprintf(stderr, "FAIL: stage metadata %s\n", names[i]); return 1;
            }
            NSData *air = fn.bitcodeData;
            nvd_air_graphics_result_t result = {0}; char msg[512] = {0};
            if (!compile(air.bytes, air.length, names[i], i + 1, &result, msg, sizeof(msg))) {
                fprintf(stderr, "FAIL: %s: %s\n", names[i], msg); return 1;
            }
            if (!result.code.sass_code || !result.code.sass_size || result.code.sass_size % 16 ||
                result.code.sm_version != 75 || !result.header[0] ||
                result.code.buffer_binding_mask != (i ? 0U : 1U)) {
                fprintf(stderr, "FAIL: graphics code/header metadata\n"); destroy(&result.code); return 1;
            }
            printf("PASS: %s SM75 SASS=%u B GPRs=%u SPH=%08x buffers=%x\n", names[i],
                result.code.sass_size, result.code.num_gprs, result.header[0], result.code.buffer_binding_mask);
            destroy(&result.code);
            if (compile(air.bytes, air.length, names[i], 2 - i, &result, msg, sizeof(msg))) {
                destroy(&result.code); fprintf(stderr, "FAIL: mismatched graphics stage accepted\n"); return 1;
            }
        }
        puts("PASS: vertex/fragment AIR to NIR/NAK and stage rejection; GPU execution NOT tested");
        return 0;
    }
}
