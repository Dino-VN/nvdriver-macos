/* SPDX-License-Identifier: MIT
 *
 * Offline MSL -> AIR bitcode dumper using NVDMetal.bundle.
 *
 * Usage:
 *   nvd-msl2air <path-to-NVDMetal> <input.metal> <kernel_name> <output.air>
 *
 * Runs completely offline (port = IO_OBJECT_NULL, works under (deny iokit-open)).
 */

#import <Foundation/Foundation.h>
#import <IOKit/IOKitLib.h>
#import <Metal/Metal.h>

#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>

@protocol NVDTestDeviceInit <NSObject>
- (nullable instancetype)initWithAcceleratorPort:(io_service_t)port;
@end

int
main(int argc, char **argv)
{
    @autoreleasepool {
        if (argc != 5) {
            fprintf(stderr,
                    "Usage: %s <NVDMetal-binary> <input.metal> <kernel_name> <output.air>\n",
                    argv[0]);
            return EXIT_FAILURE;
        }

        const char *bundleBin = argv[1];
        NSString *mslPath = [NSString stringWithUTF8String:argv[2]];
        NSString *kernelName = [NSString stringWithUTF8String:argv[3]];
        NSString *outPath = [NSString stringWithUTF8String:argv[4]];

        void *handle = dlopen(bundleBin, RTLD_NOW | RTLD_LOCAL);
        if (!handle) {
            fprintf(stderr, "dlopen(%s) failed: %s\n", bundleBin, dlerror());
            return EXIT_FAILURE;
        }

        Class nvdDeviceClass = NSClassFromString(@"NVDMTLDevice");
        if (!nvdDeviceClass) {
            fprintf(stderr, "NVDMTLDevice class not found\n");
            return EXIT_FAILURE;
        }

        id<MTLDevice> device =
            [[nvdDeviceClass alloc] initWithAcceleratorPort:IO_OBJECT_NULL];
        if (!device) {
            fprintf(stderr, "initWithAcceleratorPort:IO_OBJECT_NULL returned nil\n");
            return EXIT_FAILURE;
        }

        NSError *err = nil;
        NSString *source = [NSString stringWithContentsOfFile:mslPath
                                                     encoding:NSUTF8StringEncoding
                                                        error:&err];
        if (!source) {
            fprintf(stderr, "Failed to read %s: %s\n", argv[2],
                    err ? err.localizedDescription.UTF8String : "unknown error");
            return EXIT_FAILURE;
        }

        id<MTLLibrary> lib = [device newLibraryWithSource:source options:nil error:&err];
        if (!lib) {
            fprintf(stderr, "MSL compilation failed: %s\n",
                    err ? err.localizedDescription.UTF8String : "unknown error");
            return EXIT_FAILURE;
        }

        id<MTLFunction> fn = [lib newFunctionWithName:kernelName];
        if (!fn) {
            fprintf(stderr, "Kernel '%s' not found in compiled library\n", argv[3]);
            return EXIT_FAILURE;
        }

        if (![fn respondsToSelector:@selector(bitcodeData)]) {
            fprintf(stderr, "MTLFunction does not respond to -bitcodeData\n");
            return EXIT_FAILURE;
        }

        NSData *bc = [(id)fn performSelector:@selector(bitcodeData)];
        if (!bc || bc.length < 20) {
            fprintf(stderr, "bitcodeData is empty or too short (%lu bytes)\n",
                    (unsigned long)bc.length);
            return EXIT_FAILURE;
        }

        if (![bc writeToFile:outPath options:NSDataWritingAtomic error:&err]) {
            fprintf(stderr, "Failed to write %s: %s\n", argv[4],
                    err ? err.localizedDescription.UTF8String : "unknown error");
            return EXIT_FAILURE;
        }

        uint32_t magic = 0;
        [bc getBytes:&magic length:sizeof(magic)];
        fprintf(stderr, "nvd-msl2air: '%s' -> %s (%lu bytes, magic=0x%08x)\n",
                argv[3], argv[4], (unsigned long)bc.length, magic);
        return EXIT_SUCCESS;
    }
}
