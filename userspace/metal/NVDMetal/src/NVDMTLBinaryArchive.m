/* SPDX-License-Identifier: MIT
 * Metal/MTLBinaryArchive.h. NVD archives store compiled SM75 SASS binaries
 * plus backend shader metadata (nvd_shader_info_t, graphics SPH header,
 * texture/sampler masks) so pipeline creation can skip AIR->NIR->NAK on
 * binary archive hits and fail cleanly on MTLPipelineOptionFailOnBinaryArchiveMiss.
 */
#import "NVDMTLPrivate.h"
#import <CommonCrypto/CommonDigest.h>

#include <string.h>

// Private format, independent of Apple's Mach-O slices. Check the prefix
// before reading the payload (RenderBox ships a multi-megabyte archive).
static const char archivePrefixV1[] = "NVDMetal-SM75-v1\n";
static const char archivePrefixV2[] = "NVDMetal-SM75-v2\n";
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

static void hashLinkedFunctionInto(CC_SHA256_CTX *ctx, id<MTLFunction> lf)
{
    NSString *name = lf.name ?: @"";
    const char *utf8 = name.UTF8String ?: "";
    uint32_t nameLen = (uint32_t)strlen(utf8);
    CC_SHA256_Update(ctx, &nameLen, sizeof(nameLen));
    CC_SHA256_Update(ctx, utf8, nameLen);

    NSData *bc = nvdExtractFunctionBitcode(lf);
    uint32_t bcLen = (bc.length <= UINT32_MAX) ? (uint32_t)bc.length : 0;
    CC_SHA256_Update(ctx, &bcLen, sizeof(bcLen));
    if (bcLen > 0)
        CC_SHA256_Update(ctx, bc.bytes, bcLen);

    uint32_t cIdx[64];
    size_t cCount = 0;
    NSArray<NSData *> *cVals = nvdExtractFunctionConstantEntries(lf, cIdx, 64, &cCount);
    if (cCount > 64) cCount = 64;
    uint32_t n32 = (uint32_t)cCount;
    CC_SHA256_Update(ctx, &n32, sizeof(n32));
    for (size_t i = 0; i < cCount; i++) {
        CC_SHA256_Update(ctx, &cIdx[i], sizeof(cIdx[i]));
        NSData *d = cVals[i];
        uint32_t dl = (uint32_t)d.length;
        CC_SHA256_Update(ctx, &dl, sizeof(dl));
        if (dl > 0)
            CC_SHA256_Update(ctx, d.bytes, dl);
    }
}

// Compute a deterministic archive key for a function (and optional
// specialization constants / linked functions). Keeps the exact v1 key string
// when unspecialized with no linked functions so addFunctionWithDescriptor:
// and addComputePipelineFunctionsWithDescriptor: deduplicate identically.
static NSString *shaderKeyForFunction(id<MTLFunction> function,
                                      MTLLinkedFunctions * _Nullable linkedFunctions)
{
    if ([function isKindOfClass:NVDMTLFunction.class] &&
        ((NVDMTLFunction *)function).irKind != NVD_SHADER_IR_AIR)
        return nil;
    NSData *air = nvdExtractFunctionBitcode(function);
    unsigned char digest[CC_SHA256_DIGEST_LENGTH];
    if (!air.length || air.length > UINT32_MAX || !function.name.length)
        return nil;
    CC_SHA256(air.bytes, (CC_LONG)air.length, digest);
    NSData *hash = [NSData dataWithBytes:digest length:sizeof(digest)];
    NSString *baseKey = [NSString stringWithFormat:@"%lu/%@/%@",
                         (unsigned long)function.functionType,
                         [hash base64EncodedStringWithOptions:0],
                         function.name];

    uint32_t rootIdx[64];
    size_t rootCount = 0;
    NSArray<NSData *> *rootVals = nvdExtractFunctionConstantEntries(function, rootIdx, 64, &rootCount);
    if (rootCount > 64) rootCount = 64;

    NSMutableArray<id<MTLFunction>> *linked = [NSMutableArray array];
    if (linkedFunctions) {
        if (linkedFunctions.functions.count) [linked addObjectsFromArray:linkedFunctions.functions];
        if (linkedFunctions.privateFunctions.count) [linked addObjectsFromArray:linkedFunctions.privateFunctions];
        if (linkedFunctions.binaryFunctions.count) [linked addObjectsFromArray:linkedFunctions.binaryFunctions];
        NSArray<NSString *> *gkeys = [linkedFunctions.groups.allKeys sortedArrayUsingSelector:@selector(compare:)];
        for (NSString *gk in gkeys) {
            NSArray<id<MTLFunction>> *arr = linkedFunctions.groups[gk];
            if (arr.count) [linked addObjectsFromArray:arr];
        }
    }

    if (rootCount == 0 && linked.count == 0)
        return baseKey;

    CC_SHA256_CTX specCtx;
    CC_SHA256_Init(&specCtx);
    uint32_t rc = (uint32_t)rootCount;
    CC_SHA256_Update(&specCtx, &rc, sizeof(rc));
    for (size_t i = 0; i < rootCount; i++) {
        CC_SHA256_Update(&specCtx, &rootIdx[i], sizeof(rootIdx[i]));
        NSData *d = rootVals[i];
        uint32_t dl = (uint32_t)d.length;
        CC_SHA256_Update(&specCtx, &dl, sizeof(dl));
        if (dl > 0)
            CC_SHA256_Update(&specCtx, d.bytes, dl);
    }
    uint32_t lc = (uint32_t)linked.count;
    CC_SHA256_Update(&specCtx, &lc, sizeof(lc));
    for (id<MTLFunction> lf in linked)
        hashLinkedFunctionInto(&specCtx, lf);

    unsigned char specDigest[CC_SHA256_DIGEST_LENGTH];
    CC_SHA256_Final(specDigest, &specCtx);
    NSData *specHash = [NSData dataWithBytes:specDigest length:sizeof(specDigest)];
    return [NSString stringWithFormat:@"%@/%@", baseKey, [specHash base64EncodedStringWithOptions:0]];
}

static NSString *_Nullable stitchedKeyForDescriptor(MTLStitchedLibraryDescriptor *descriptor)
{
    if (!descriptor || descriptor.functionGraphs.count == 0)
        return nil;
    CC_SHA256_CTX ctx;
    CC_SHA256_Init(&ctx);
    uint32_t gcount = (uint32_t)descriptor.functionGraphs.count;
    CC_SHA256_Update(&ctx, &gcount, sizeof(gcount));
    for (MTLFunctionStitchingGraph *g in descriptor.functionGraphs) {
        const char *gname = g.functionName.UTF8String ?: "";
        uint32_t gl = (uint32_t)strlen(gname);
        CC_SHA256_Update(&ctx, &gl, sizeof(gl));
        CC_SHA256_Update(&ctx, gname, gl);
    }
    uint32_t fcount = (uint32_t)descriptor.functions.count;
    CC_SHA256_Update(&ctx, &fcount, sizeof(fcount));
    for (id<MTLFunction> fn in descriptor.functions)
        hashLinkedFunctionInto(&ctx, fn);
    unsigned char digest[CC_SHA256_DIGEST_LENGTH];
    CC_SHA256_Final(digest, &ctx);
    NSData *hash = [NSData dataWithBytes:digest length:sizeof(digest)];
    return [NSString stringWithFormat:@"stitched/%@", [hash base64EncodedStringWithOptions:0]];
}

static NSDictionary *encodePrecompiledMeta(const nvd_shader_precompiled_t *pc)
{
    NSMutableDictionary *d = [NSMutableDictionary dictionary];
    d[@"info"] = [NSData dataWithBytes:&pc->info length:sizeof(pc->info)];
    if (pc->has_graphics_header)
        d[@"header"] = [NSData dataWithBytes:pc->graphics_header length:sizeof(pc->graphics_header)];
    d[@"reqTex"] = @(pc->required_textures);
    d[@"reqSamp"] = @(pc->required_samplers);
    d[@"writesTex"] = @(pc->writes_texture ? YES : NO);
    return d;
}

static BOOL decodePrecompiledMeta(NSDictionary *meta, NSData *sass, uint32_t stage,
                                  nvd_shader_precompiled_t *out)
{
    if (!sass.length || (sass.length % 16) != 0 || !out)
        return NO;
    memset(out, 0, sizeof(*out));
    out->sass_bytes = (const uint8_t *)sass.bytes;
    out->sass_size = sass.length;
    out->info.sm_version = 75;
    out->info.stage = stage;
    out->info.sass_size = (uint32_t)sass.length;
    out->info.max_total_threads_per_threadgroup = 1024;
    out->info.thread_execution_width = 32;

    if (![meta isKindOfClass:[NSDictionary class]])
        return NO;
    NSData *infoData = meta[@"info"];
    if (![infoData isKindOfClass:[NSData class]] || infoData.length != sizeof(out->info))
        return NO;
    memcpy(&out->info, infoData.bytes, sizeof(out->info));
    out->info.sass_size = (uint32_t)sass.length;
    out->info.stage = stage;

    NSData *hdrData = meta[@"header"];
    if ([hdrData isKindOfClass:[NSData class]] && hdrData.length == sizeof(out->graphics_header)) {
        memcpy(out->graphics_header, hdrData.bytes, sizeof(out->graphics_header));
        out->has_graphics_header = YES;
    }
    if ([meta[@"reqTex"] isKindOfClass:[NSNumber class]])
        out->required_textures = [meta[@"reqTex"] unsignedIntValue];
    if ([meta[@"reqSamp"] isKindOfClass:[NSNumber class]])
        out->required_samplers = [meta[@"reqSamp"] unsignedIntValue];
    if ([meta[@"writesTex"] isKindOfClass:[NSNumber class]])
        out->writes_texture = [meta[@"writesTex"] boolValue];
    return YES;
}

@implementation NVDMTLBinaryArchive {
    NVDMTLDevice *_device;
    NSMutableDictionary<NSString *, NSData *> *_entries;
    NSMutableDictionary<NSString *, NSDictionary *> *_meta;
    NSMutableSet<NSString *> *_stitchedKeys;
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
    _meta = [NSMutableDictionary dictionary];
    _stitchedKeys = [NSMutableSet set];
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
    const NSUInteger prefixLength = sizeof(archivePrefixV1) - 1;
    NSData *prefix = [file readDataUpToLength:prefixLength error:nil];
    if (prefix.length != prefixLength) return NO;
    BOOL isV1 = (memcmp(prefix.bytes, archivePrefixV1, prefixLength) == 0);
    BOOL isV2 = (memcmp(prefix.bytes, archivePrefixV2, prefixLength) == 0);
    if (!isV1 && !isV2) return NO;

    unsigned long long length = 0;
    if (![file seekToEndReturningOffset:&length error:nil] || length <= prefixLength ||
        length - prefixLength > maxPayload || ![file seekToOffset:prefixLength error:nil]) return NO;
    NSData *data = [file readDataUpToLength:length - prefixLength error:nil];
    if (data.length != length - prefixLength || data.length < 8 || memcmp(data.bytes, "bplist00", 8)) return NO;
    NSDictionary *root = [NSPropertyListSerialization propertyListWithData:data
        options:NSPropertyListImmutable format:NULL error:nil];
    if (![root isKindOfClass:NSDictionary.class]) return NO;

    NSDictionary *entries = isV2 ? root[@"entries"] : root;
    if (![entries isKindOfClass:NSDictionary.class]) return NO;
    for (NSString *key in entries) {
        NSData *code = entries[key];
        if (![key isKindOfClass:NSString.class] || !key.length ||
            ![code isKindOfClass:NSData.class] || !code.length || code.length % 16) return NO;
    }
    _entries = [entries mutableCopy];
    _meta = [NSMutableDictionary dictionary];
    _stitchedKeys = [NSMutableSet set];

    if (isV2) {
        NSDictionary *meta = root[@"meta"];
        if ([meta isKindOfClass:NSDictionary.class]) {
            for (NSString *key in meta) {
                if ([key isKindOfClass:NSString.class] && [meta[key] isKindOfClass:NSDictionary.class])
                    _meta[key] = meta[key];
            }
        }
        NSArray *stitched = root[@"stitched"];
        if ([stitched isKindOfClass:NSArray.class]) {
            for (id sk in stitched) {
                if ([sk isKindOfClass:NSString.class])
                    [_stitchedKeys addObject:sk];
            }
        }
    }
    return YES;
}

- (BOOL)serializeToURL:(NSURL *)url error:(NSError **)error
{
    if (!url.isFileURL)
        return archiveError(error, MTLBinaryArchiveErrorInvalidFile, @"A file URL is required");
    NSDictionary *snapshot;
    @synchronized (self) {
        snapshot = @{
            @"entries": [_entries copy],
            @"meta": [_meta copy],
            @"stitched": [_stitchedKeys allObjects],
        };
    }
    NSData *payload = [NSPropertyListSerialization dataWithPropertyList:snapshot
        format:NSPropertyListBinaryFormat_v1_0 options:0 error:error];
    if (!payload) return NO;
    if (payload.length > maxPayload)
        return archiveError(error, MTLBinaryArchiveErrorInvalidFile, @"NVDMetal archive exceeds 64 MiB");
    NSMutableData *data = [NSMutableData dataWithBytes:archivePrefixV2 length:sizeof(archivePrefixV2) - 1];
    [data appendData:payload];
    return [data writeToURL:url options:NSDataWritingAtomic error:error];
}

- (BOOL)lookupPrecompiledForFunction:(id<MTLFunction>)function
                     linkedFunctions:(nullable MTLLinkedFunctions *)linkedFunctions
                               stage:(uint32_t)stage
                             outSass:(NSData * _Nullable * _Nonnull)outSass
                      outPrecompiled:(nvd_shader_precompiled_t *)outPrecompiled
{
    if (outSass)
        *outSass = nil;
    NSString *key = shaderKeyForFunction(function, linkedFunctions);
    if (!key)
        return NO;
    NSData *sass = nil;
    NSDictionary *meta = nil;
    @synchronized (self) {
        sass = _entries[key];
        meta = _meta[key];
    }
    if (!sass.length)
        return NO;
    if (outSass)
        *outSass = sass;
    if (outPrecompiled) {
        if (!decodePrecompiledMeta(meta, sass, stage, outPrecompiled)) {
            /* Legacy v1 entry without metadata: still report hit with raw SASS
             * bytes (caller decides whether metadata is sufficient to skip IR). */
            memset(outPrecompiled, 0, sizeof(*outPrecompiled));
            outPrecompiled->sass_bytes = (const uint8_t *)sass.bytes;
            outPrecompiled->sass_size = sass.length;
        }
    }
    return YES;
}

- (BOOL)hasStitchedLibraryForDescriptor:(MTLStitchedLibraryDescriptor *)descriptor
{
    NSString *key = stitchedKeyForDescriptor(descriptor);
    if (!key)
        return NO;
    @synchronized (self) {
        return [_stitchedKeys containsObject:key];
    }
}

- (BOOL)addComputePipelineFunctionsWithDescriptor:(MTLComputePipelineDescriptor *)descriptor error:(NSError **)error
{
    id<MTLFunction> fn = descriptor.computeFunction;
    if (fn.device != _device || fn.functionType != MTLFunctionTypeKernel ||
        ![fn respondsToSelector:@selector(bitcodeData)])
        return compilationError(error, @"A compute function from this device is required");
    MTLComputePipelineDescriptor *compileDesc = [descriptor copy];
    compileDesc.binaryArchives = nil;
    NSError *failure = nil;
    __attribute__((objc_precise_lifetime)) NVDMTLComputePipelineState *state =
        (id)[_device newComputePipelineStateWithDescriptor:compileDesc
                                                   options:MTLPipelineOptionNone
                                                reflection:nil
                                                     error:&failure];
    NSString *key = state ? shaderKeyForFunction(fn, descriptor.linkedFunctions) : nil;
    if (!key || !state.sassData.length)
        return compilationError(error, failure.localizedDescription ?: @"Missing compute shader binary");

    NSDictionary *metaDict = nil;
    nvd_backend_t *backend = _device.backend;
    nvd_shader_precompiled_t pc;
    if (backend && backend->ops && backend->ops->shader_get_precompiled &&
        backend->ops->shader_get_precompiled(backend, state.backendShader, &pc)) {
        metaDict = encodePrecompiledMeta(&pc);
    }
    @synchronized (self) {
        _entries[key] = state.sassData;
        if (metaDict)
            _meta[key] = metaDict;
    }
    return YES;
}

- (BOOL)addRenderPipelineFunctionsWithDescriptor:(MTLRenderPipelineDescriptor *)descriptor error:(NSError **)error
{
    MTLRenderPipelineDescriptor *compileDesc = [descriptor copy];
    compileDesc.binaryArchives = nil;
    NSError *failure = nil;
    // shader_sass_bytes / shader_get_precompiled borrow storage owned by the pipeline's backend shaders.
    __attribute__((objc_precise_lifetime)) NVDMTLRenderPipelineState *state =
        (id)[_device newRenderPipelineStateWithDescriptor:compileDesc error:&failure];
    if (!state) return compilationError(error, failure.localizedDescription ?: @"Invalid render pipeline");
    nvd_backend_t *backend = _device.backend;
    if (!backend->ops->shader_sass_bytes)
        return compilationError(error, @"Render shader binaries are unavailable");
    NSMutableDictionary *stages = [NSMutableDictionary dictionary];
    NSMutableDictionary *stageMetas = [NSMutableDictionary dictionary];
    for (id<MTLFunction> fn in @[descriptor.vertexFunction, descriptor.fragmentFunction]) {
        nvd_shader_t *shader = fn.functionType == MTLFunctionTypeVertex ? state.vertexShader : state.fragmentShader;
        size_t size = 0;
        const void *bytes = backend->ops->shader_sass_bytes(backend, shader, &size);
        NSString *key = shaderKeyForFunction(fn, nil);
        if (!key || !bytes || !size) return compilationError(error, @"Missing render shader binary");
        stages[key] = [NSData dataWithBytes:bytes length:size];
        nvd_shader_precompiled_t pc;
        if (backend->ops->shader_get_precompiled &&
            backend->ops->shader_get_precompiled(backend, shader, &pc)) {
            stageMetas[key] = encodePrecompiledMeta(&pc);
        }
    }
    @synchronized (self) {
        [_entries addEntriesFromDictionary:stages];
        [_meta addEntriesFromDictionary:stageMetas];
    }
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
    NSError *buildErr = nil;
    id<MTLLibrary> lib = nvdBuildStitchedLibrary(_device, descriptor, &buildErr);
    if (!lib)
        return compilationError(error, buildErr.localizedDescription ?: @"Invalid stitched library descriptor");
    NSString *skey = stitchedKeyForDescriptor(descriptor);
    if (!skey)
        return compilationError(error, @"Could not key stitched library descriptor");
    @synchronized (self) {
        [_stitchedKeys addObject:skey];
    }
    return YES;
}

// Metal.framework 25G342 MTLBinaryArchiveSPI, keys @16@0:8 and options
// Q16@0:8. RenderBox only passes successful archives on to descriptors.
- (NSArray<NSString *> *)keys
{
    @synchronized (self) { return _entries.allKeys; }
}

@end
