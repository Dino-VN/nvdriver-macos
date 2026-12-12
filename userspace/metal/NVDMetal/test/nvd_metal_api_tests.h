/* SPDX-License-Identifier: MIT */
#import <Metal/Metal.h>

enum { Width = 256, Height = 160, Pitch = 1152, Guard = 256 };

typedef const char *(*NVDBackendError)(void);

NSDictionary *nvdTestResult(NSString *name, NSString *state, NSString *detail, NSData *image);
NSArray<NSDictionary *> *nvdRunAdditionalTests(id<MTLDevice> device, NVDBackendError backendError);
NSDictionary *nvdRunQueueLifetimeTest(id<MTLDevice> device, NVDBackendError backendError);
