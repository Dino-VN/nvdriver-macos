/* SPDX-License-Identifier: MIT
 * Metal/MTLBinaryArchive.h. NVD archives contain compiled SM75 shader
 * snapshots. The backends currently compile from IR only, so file contents
 * are never submitted as executable code.
 */
#import "NVDMTLPrivate.h"
#import <CommonCrypto/CommonDigest.h>

// Private format, independent of Apple's Mach-O slices. Check the prefix
// before reading the payload (RenderBox ships a multi-megabyte archive).
static const char archivePrefix[] = "NVDMetal-SM75-v1\n";
static const NSUInteger maxPayload = 64 * 1024 * 1024;

static BOOL archiveError(NSError **error, MTLBinaryArchiveError code, NSString *message)
{
    if (error)
        *error = [NSError errorWithDomain:MTLBinaryArchiveDomain code:code
                                userInfo:@{NSLocalizedDescriptionKey: message}];
    return NO;
}

static BOOL compilationError(NSError **error, NSString *message)
{
    return archiveError(error, MTLBinaryArchiveErrorCompilationFailure, message);
}

// The compiler inputs in nvd_metal_backend.h are entry point, stage, IR
// kind and bytes. Only AIR produces real SM75 binaries on both backends.
static NSString *shaderKey(id<MTLFunction> function)
{
    if ([function isKindOfClass:NVDMTLFunction.class] &&
        ((NVDMTLFunction *)function).irKind != NVD_SHADER_IR_AIR) return nil;
    NSData *air = [(id)function bitcodeData];
    unsigned char digest[CC_SHA256_DIGEST_LENGTH];
    if (!air.length || air.length > UINT32_MAX || !function.name.length) return nil;
    CC_SHA256(air.bytes, (CC_LONG)air.length, digest);
    NSData *hash = [NSData dataWithBytes:digest length:sizeof(digest)];
    return [NSString stringWithFormat:@"%lu/%@/%@", (unsigned long)function.functionType,
            [hash base64EncodedStringWithOptions:0], function.name];
}

@implementation NVDMTLBinaryArchive {
    NVDMTLDevice *_device;
    NSMutableDictionary<NSString *, NSData *> *_entries;
}

@synthesize label = _label;
@synthesize options = _options;

- (id<MTLDevice>)device { return _device; }

- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                             descriptor:(MTLBinaryArchiveDescriptor *)descriptor
                                options:(NSUInteger)options
                                  error:(NSError **)error
{
    self = [super init];
    if (!self) return nil;
    if (!descriptor || !device) {
        archiveError(error, MTLBinaryArchiveErrorInvalidFile, @"Missing archive descriptor or device");
        return nil;
    }
    _device = device;
    _options = options;
    _entries = [NSMutableDictionary dictionary];
    NSURL *url = descriptor.url;
    if (url && ![self loadArchive:url]) {
        // RenderBox 7.4.25 +0x6b621 logs this error and keeps its library.
        // Returning a dummy hit would enable fail-on-miss function options.
        archiveError(error, MTLBinaryArchiveErrorInvalidFile, @"Invalid or incompatible NVDMetal binary archive");
        return nil;
    }
    return self;
}

- (BOOL)loadArchive:(NSURL *)url
{
    if (!url.isFileURL) return NO;
    NSFileHandle *file = [NSFileHandle fileHandleForReadingFromURL:url error:nil];
    if (!file) return NO;
    const NSUInteger prefixLength = sizeof(archivePrefix) - 1;
    NSData *prefix = [file readDataUpToLength:prefixLength error:nil];
    if (prefix.length != prefixLength || memcmp(prefix.bytes, archivePrefix, prefixLength)) return NO;
    unsigned long long length = 0;
    if (![file seekToEndReturningOffset:&length error:nil] || length <= prefixLength ||
        length - prefixLength > maxPayload || ![file seekToOffset:prefixLength error:nil]) return NO;
    NSData *data = [file readDataUpToLength:length - prefixLength error:nil];
    if (data.length != length - prefixLength || data.length < 8 || memcmp(data.bytes, "bplist00", 8)) return NO;
    NSDictionary *entries = [NSPropertyListSerialization propertyListWithData:data
        options:NSPropertyListImmutable format:NULL error:nil];
    if (![entries isKindOfClass:NSDictionary.class]) return NO;
    for (NSString *key in entries) {
        NSData *code = entries[key];
        if (![key isKindOfClass:NSString.class] || !key.length ||
            ![code isKindOfClass:NSData.class] || !code.length || code.length % 16) return NO;
    }
    _entries = [entries mutableCopy];
    return YES;
}

- (BOOL)serializeToURL:(NSURL *)url error:(NSError **)error
{
    if (!url.isFileURL)
        return archiveError(error, MTLBinaryArchiveErrorInvalidFile, @"A file URL is required");
    NSDictionary *snapshot;
    @synchronized (self) { snapshot = [_entries copy]; }
    NSData *payload = [NSPropertyListSerialization dataWithPropertyList:snapshot
        format:NSPropertyListBinaryFormat_v1_0 options:0 error:error];
    if (!payload) return NO;
    if (payload.length > maxPayload)
        return archiveError(error, MTLBinaryArchiveErrorInvalidFile, @"NVDMetal archive exceeds 64 MiB");
    NSMutableData *data = [NSMutableData dataWithBytes:archivePrefix length:sizeof(archivePrefix) - 1];
    [data appendData:payload];
    return [data writeToURL:url options:NSDataWritingAtomic error:error];
}

- (BOOL)addComputePipelineFunctionsWithDescriptor:(MTLComputePipelineDescriptor *)descriptor error:(NSError **)error
{
    id<MTLFunction> fn = descriptor.computeFunction;
    if (fn.device != _device || fn.functionType != MTLFunctionTypeKernel ||
        ![fn respondsToSelector:@selector(bitcodeData)])
        return compilationError(error, @"A compute function from this device is required");
    NSError *failure = nil;
    NVDMTLComputePipelineState *state = (id)[_device newComputePipelineStateWithDescriptor:descriptor
        options:MTLPipelineOptionNone reflection:nil error:&failure];
    NSString *key = state ? shaderKey(fn) : nil;
    if (!key || !state.sassData.length)
        return compilationError(error, failure.localizedDescription ?: @"Missing compute shader binary");
    @synchronized (self) { _entries[key] = state.sassData; }
    return YES;
}

- (BOOL)addRenderPipelineFunctionsWithDescriptor:(MTLRenderPipelineDescriptor *)descriptor error:(NSError **)error
{
    NSError *failure = nil;
    // shader_sass_bytes borrows storage owned by the pipeline's backend shaders.
    __attribute__((objc_precise_lifetime)) NVDMTLRenderPipelineState *state =
        (id)[_device newRenderPipelineStateWithDescriptor:descriptor error:&failure];
    if (!state) return compilationError(error, failure.localizedDescription ?: @"Invalid render pipeline");
    nvd_backend_t *backend = _device.backend;
    if (!backend->ops->shader_sass_bytes)
        return compilationError(error, @"Render shader binaries are unavailable");
    NSMutableDictionary *stages = [NSMutableDictionary dictionary];
    for (id<MTLFunction> fn in @[descriptor.vertexFunction, descriptor.fragmentFunction]) {
        nvd_shader_t *shader = fn.functionType == MTLFunctionTypeVertex ? state.vertexShader : state.fragmentShader;
        size_t size = 0;
        const void *bytes = backend->ops->shader_sass_bytes(backend, shader, &size);
        NSString *key = shaderKey(fn);
        if (!key || !bytes || !size) return compilationError(error, @"Missing render shader binary");
        stages[key] = [NSData dataWithBytes:bytes length:size];
    }
    @synchronized (self) { [_entries addEntriesFromDictionary:stages]; }
    return YES;
}

- (BOOL)addFunctionWithDescriptor:(MTLFunctionDescriptor *)descriptor library:(id<MTLLibrary>)library
                            error:(NSError **)error
{
    if (library.device != _device || !descriptor.name.length)
        return compilationError(error, @"A function name and library from this device are required");
    id<MTLFunction> fn = descriptor.constantValues ?
        [library newFunctionWithName:descriptor.name constantValues:descriptor.constantValues error:nil] :
        [library newFunctionWithName:descriptor.name];
    if (fn.functionType != MTLFunctionTypeKernel)
        return compilationError(error, @"Only compute entry points can be archived individually");
    MTLComputePipelineDescriptor *compute = [MTLComputePipelineDescriptor new];
    compute.computeFunction = fn;
    return [self addComputePipelineFunctionsWithDescriptor:compute error:error];
}

// These stages have no compiler path on this device. See NVDMTLDevice.m
// capability queries and userspace/air/include/nvd_air_compiler.h.
- (BOOL)addTileRenderPipelineFunctionsWithDescriptor:(MTLTileRenderPipelineDescriptor *)descriptor error:(NSError **)error
{
    (void)descriptor;
    return compilationError(error, @"Tile pipelines are unsupported");
}

- (BOOL)addMeshRenderPipelineFunctionsWithDescriptor:(MTLMeshRenderPipelineDescriptor *)descriptor error:(NSError **)error
{
    (void)descriptor;
    return compilationError(error, @"Mesh pipelines are unsupported");
}

- (BOOL)addLibraryWithDescriptor:(MTLStitchedLibraryDescriptor *)descriptor error:(NSError **)error
{
    (void)descriptor;
    return compilationError(error, @"Stitched libraries are unsupported");
}

// Metal.framework 25G342 MTLBinaryArchiveSPI, keys @16@0:8 and options
// Q16@0:8. RenderBox only passes successful archives on to descriptors.
- (NSArray<NSString *> *)keys
{
    @synchronized (self) { return _entries.allKeys; }
}

@end
