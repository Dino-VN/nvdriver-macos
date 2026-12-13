/* SPDX-License-Identifier: MIT
 *
 * NVDMTLBuffer & NVDMTLTexture (subclasses of _MTLResource).
 */

#import "NVDMTLPrivate.h"
#import <IOSurface/IOSurface.h>
#import <os/log.h>
#include "nvd_pushbuf.h"
#include "nvd_rmapi_backend.h"

#include <math.h>
#include <stdatomic.h>
#include <string.h>

// Metal 487.4.4 MTLTextureDescriptorInternal SPI, measured with the ObjC
// runtime: isDrawable c16@0:8. Preserve QuartzCore's descriptor metadata.
@interface MTLTextureDescriptor (NVDDrawableMetadata)
- (BOOL)isDrawable;
@end

static BOOL
nvdSamplerAddressMode(MTLSamplerAddressMode mode,
                      nvd_sampler_address_mode_t *legacyOut,
                      nvd_sampler_address_ex_t *exOut)
{
    switch (mode) {
    case MTLSamplerAddressModeClampToEdge:
        *legacyOut = NVD_SAMPLER_CLAMP_TO_EDGE;
        *exOut = NVD_SAMPLER_EX_CLAMP_TO_EDGE;
        return YES;
    case MTLSamplerAddressModeMirrorClampToEdge:
        *legacyOut = NVD_SAMPLER_MIRROR_CLAMP_TO_EDGE;
        *exOut = NVD_SAMPLER_EX_MIRROR_CLAMP_TO_EDGE;
        return YES;
    case MTLSamplerAddressModeRepeat:
        *legacyOut = NVD_SAMPLER_REPEAT;
        *exOut = NVD_SAMPLER_EX_REPEAT;
        return YES;
    case MTLSamplerAddressModeMirrorRepeat:
        *legacyOut = NVD_SAMPLER_MIRROR_REPEAT;
        *exOut = NVD_SAMPLER_EX_MIRROR_REPEAT;
        return YES;
    case MTLSamplerAddressModeClampToZero:
        *legacyOut = NVD_SAMPLER_CLAMP_TO_EDGE;
        *exOut = NVD_SAMPLER_EX_CLAMP_TO_ZERO;
        return YES;
    case MTLSamplerAddressModeClampToBorderColor:
        *legacyOut = NVD_SAMPLER_CLAMP_TO_EDGE;
        *exOut = NVD_SAMPLER_EX_CLAMP_TO_BORDER;
        return YES;
    default: return NO;
    }
}

static _Atomic uint64_t g_nextSamplerResourceID = 0x100000ULL;

@implementation NVDMTLSamplerState {
    NVDMTLDevice *_device;
    NSString *_label;
    nvd_sampler_desc_ex_t _extendedSampler;
    uint64_t _resourceID;
}

- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device descriptor:(MTLSamplerDescriptor *)d
{
    if (!device || !d || d.maxAnisotropy < 1 || d.maxAnisotropy > 16 ||
        isnan(d.lodMinClamp) || d.lodMinClamp < 0 ||
        isnan(d.lodMaxClamp) || d.lodMaxClamp < 0 ||
        d.minFilter > MTLSamplerMinMagFilterLinear || d.magFilter > MTLSamplerMinMagFilterLinear ||
        d.mipFilter > MTLSamplerMipFilterLinear ||
        d.compareFunction > MTLCompareFunctionAlways ||
        d.borderColor > MTLSamplerBorderColorOpaqueWhite)
        return nil;

    float lodBias = 0.0f;
    nvd_sampler_reduction_mode_t reductionMode = NVD_REDUCTION_WEIGHTED_AVG;
    if (@available(macOS 26.0, *)) {
        if (isnan(d.lodBias) || !isfinite(d.lodBias))
            return nil;
        lodBias = d.lodBias;
        if (d.reductionMode > MTLSamplerReductionModeMaximum)
            return nil;
        reductionMode = (nvd_sampler_reduction_mode_t)d.reductionMode;
    }

    nvd_sampler_desc_t sampler = {
        .min_linear = d.minFilter == MTLSamplerMinMagFilterLinear,
        .mag_linear = d.magFilter == MTLSamplerMinMagFilterLinear,
        .normalized_coordinates = d.normalizedCoordinates,
        .max_anisotropy = (uint32_t)d.maxAnisotropy,
    };
    nvd_sampler_desc_ex_t ex = {
        .min_linear = sampler.min_linear,
        .mag_linear = sampler.mag_linear,
        .mip_filter = (nvd_sampler_mip_filter_t)d.mipFilter,
        .normalized_coordinates = d.normalizedCoordinates,
        .max_anisotropy = (uint32_t)d.maxAnisotropy,
        .lod_min_clamp = d.lodMinClamp,
        .lod_max_clamp = d.lodMaxClamp,
        .lod_bias = lodBias,
        .compare_enable = d.compareFunction != MTLCompareFunctionNever,
        .compare_func = (nvd_compare_func_t)d.compareFunction,
        .border_color = (nvd_sampler_border_color_t)d.borderColor,
        .reduction_mode = reductionMode,
    };
    if (!nvdSamplerAddressMode(d.sAddressMode, &sampler.address[0], &ex.address[0]) ||
        !nvdSamplerAddressMode(d.tAddressMode, &sampler.address[1], &ex.address[1]) ||
        !nvdSamplerAddressMode(d.rAddressMode, &sampler.address[2], &ex.address[2]))
        return nil;

    self = [super init];
    if (self) {
        _device = device;
        _label = [d.label copy];
        _sampler = sampler;
        _extendedSampler = ex;
        _resourceID = d.supportArgumentBuffers
            ? atomic_fetch_add_explicit(&g_nextSamplerResourceID, 1, memory_order_relaxed) : 0;
    }
    return self;
}

- (nvd_sampler_desc_ex_t)extendedSampler { return _extendedSampler; }
- (BOOL)encodeTuringTSC:(uint32_t *)words { return words && nvd_encode_sampler_ex(&_extendedSampler, words); }
- (NSString *)label { return _label; }
- (id<MTLDevice>)device { return _device; }
- (MTLResourceID)gpuResourceID { return (MTLResourceID){_resourceID}; }
@end

static nvd_storage_mode_t
nvdStorageModeFromMTL(MTLStorageMode mode)
{
    switch (mode) {
    case MTLStorageModeShared:
        return NVD_STORAGE_SHARED;
    case MTLStorageModeManaged:
        return NVD_STORAGE_MANAGED;
    case MTLStorageModePrivate:
        return NVD_STORAGE_PRIVATE;
    case MTLStorageModeMemoryless:
        return NVD_STORAGE_MEMORYLESS;
    default:
        return NVD_STORAGE_SHARED;
    }
}

static uint32_t
nvdBytesPerPixel(MTLPixelFormat fmt)
{
    switch (fmt) {
    case MTLPixelFormatStencil8:
    case MTLPixelFormatA8Unorm:
    case MTLPixelFormatR8Unorm:
    case MTLPixelFormatR8Snorm:
    case MTLPixelFormatR8Uint:
    case MTLPixelFormatR8Sint:
        return 1;
    case MTLPixelFormatR16Unorm:
    case MTLPixelFormatR16Snorm:
    case MTLPixelFormatR16Uint:
    case MTLPixelFormatR16Sint:
    case MTLPixelFormatR16Float:
    case MTLPixelFormatDepth16Unorm:
    case MTLPixelFormatRG8Snorm:
    case MTLPixelFormatRG8Uint:
    case MTLPixelFormatRG8Sint:
    case MTLPixelFormatRG8Unorm:
        return 2;
    case MTLPixelFormatDepth32Float_Stencil8:
    case MTLPixelFormatX32_Stencil8:
    case MTLPixelFormatRGBA16Sint:
    case MTLPixelFormatRGBA16Snorm:
    case MTLPixelFormatRG32Uint:
    case MTLPixelFormatRG32Sint:
    case MTLPixelFormatRGBA16Float:
    case MTLPixelFormatRGBA16Unorm:
    case MTLPixelFormatRGBA16Uint:
    case MTLPixelFormatRG32Float:
        return 8;
    case MTLPixelFormatRGBA32Float:
    case MTLPixelFormatRGBA32Uint:
    case MTLPixelFormatRGBA32Sint:
        return 16;
    case MTLPixelFormatRGBA8Unorm: case MTLPixelFormatRGBA8Unorm_sRGB:
    case MTLPixelFormatBGRA8Unorm: case MTLPixelFormatBGRA8Unorm_sRGB:
    case MTLPixelFormatRGBA8Snorm: case MTLPixelFormatRGBA8Uint: case MTLPixelFormatRGBA8Sint:
    case MTLPixelFormatR32Float: case MTLPixelFormatR32Sint: case MTLPixelFormatR32Uint:
    case MTLPixelFormatRG16Float: case MTLPixelFormatRG16Unorm: case MTLPixelFormatRG16Snorm:
    case MTLPixelFormatRG16Uint: case MTLPixelFormatRG16Sint: case MTLPixelFormatDepth32Float:
    case MTLPixelFormatDepth24Unorm_Stencil8: case MTLPixelFormatX24_Stencil8:
    case MTLPixelFormatRGB10A2Unorm: case MTLPixelFormatRGB10A2Uint:
    case MTLPixelFormatBGR10A2Unorm: case MTLPixelFormatRG11B10Float: case MTLPixelFormatRGB9E5Float:
        return 4;
    default: return 0;
    }
}

// CoreVideo/CVPixelBuffer.h and Metal/MTLPixelFormat.h. The 10-bit
// surface layouts require conversion unless the packing matches l10r.
static BOOL surfaceFormatMatches(OSType format, MTLPixelFormat pixel)
{
    switch (format) {
    case 'BGRA': return pixel == MTLPixelFormatBGRA8Unorm || pixel == MTLPixelFormatBGRA8Unorm_sRGB;
    case 'RGBA': return pixel == MTLPixelFormatRGBA8Unorm || pixel == MTLPixelFormatRGBA8Unorm_sRGB;
    case 'RGhA': return pixel == MTLPixelFormatRGBA16Float;
    case 'L008': return pixel == MTLPixelFormatR8Unorm || pixel == MTLPixelFormatA8Unorm;
    case 'l10r': case 'w30r': case 'R10k':
        return pixel == MTLPixelFormatBGR10A2Unorm || pixel == MTLPixelFormatRGB10A2Unorm;
    default: return NO;
    }
}

// Convert only the pixel packing. Preserve the encoded RGB code values,
// including extended-range w30r, and supply opaque alpha for XRGB surfaces.
static void copySurfaceRow(void *dst, const void *src, NSUInteger bytes, OSType format,
                           MTLPixelFormat pixel, BOOL toSurface)
{
    if (format != 'R10k' && format != 'w30r' &&
        !(format == 'l10r' && pixel == MTLPixelFormatRGB10A2Unorm)) {
        memmove(dst, src, bytes);
        return;
    }
    for (NSUInteger i = 0; i < bytes; i += 4) {
        uint32_t v;
        memcpy(&v, (const uint8_t *)src + i, 4);
        if (!toSurface && format == 'R10k') v = CFSwapInt32BigToHost(v) >> 2;
        if (pixel == MTLPixelFormatRGB10A2Unorm)
            v = (v & 0xc00ffc00u) | ((v & 1023u) << 20) | ((v >> 20) & 1023u);
        if (format != 'l10r') {
            if (!toSurface) v |= 0xc0000000u;
            else if (format == 'R10k') v = CFSwapInt32HostToBig(v << 2);
            else v &= 0x3fffffffu;
        }
        memcpy((uint8_t *)dst + i, &v, 4);
    }
}

@implementation NVDMTLResource {
    MTLPurgeableState _purgeableState;
}

- (instancetype)init
{
    self = [super init];
    if (self) _purgeableState = MTLPurgeableStateNonVolatile;
    return self;
}

// Metal/MTLResource.h and NVDriver NVMTLResources.mm (texture views).
// The allocation owns purge state. Labels and responsibleProcess stay local.
- (NVDMTLResource *)storageResource { return self; }
- (id<MTLHeap>)heap { return nil; }

- (MTLPurgeableState)setPurgeableState:(MTLPurgeableState)state
{
    NVDMTLResource *owner = self.storageResource;
    if (owner != self) return [owner setPurgeableState:state];
    id<MTLHeap> heap = self.heap;
    if (heap) return [heap setPurgeableState:state];

    // RenderBox 7.4.25 +0x84845 switches 2/3, then queries 1 on restore.
    // As with NVDMTLHeap, permitting eviction leaves the backing resident.
    @synchronized (self) {
        MTLPurgeableState old = _purgeableState;
        if (state == MTLPurgeableStateNonVolatile || state == MTLPurgeableStateVolatile ||
            state == MTLPurgeableStateEmpty)
            _purgeableState = state;
        return old;
    }
}

// Metal.framework 25G342, MTLResourceSPI and MTLIOAccelResource.resourceSize.
- (BOOL)isPurgeable
{
    MTLPurgeableState state = [self setPurgeableState:MTLPurgeableStateKeepCurrent];
    return state == MTLPurgeableStateVolatile || state == MTLPurgeableStateEmpty;
}
- (BOOL)isWriteComplete { return [self isComplete]; }
- (NSUInteger)resourceSize { return self.allocatedSize; }
- (MTLResourceOptions)unfilteredResourceOptions { return self.resourceOptions; }

- (kern_return_t)setOwnerWithIdentity:(task_id_token_t)identity
{
    // QuartzCore +0x24d449. The backend cannot reassign VM accounting.
    (void)identity;
    return KERN_NOT_SUPPORTED;
}

// Compare byte spans within the same allocation, including overlapping
// placement ranges and automatic ranges reused after makeAliasable.
- (NSRange)storageRange { return NSMakeRange(0, self.allocatedSize); }

- (BOOL)doesAliasResource:(id<MTLResource>)resource
{
    if (resource == self) return YES;
    if (![resource isKindOfClass:NVDMTLResource.class]) return NO;
    NVDMTLResource *other = (NVDMTLResource *)resource;
    if (self.storageResource != other.storageResource && (!self.heap || self.heap != other.heap))
        return NO;
    return NSIntersectionRange(self.storageRange, other.storageRange).length != 0;
}

- (BOOL)doesAliasAllResources:(const id<MTLResource> *)resources count:(NSUInteger)count
{
    for (NSUInteger i = 0; i < count; i++)
        if (![self doesAliasResource:resources[i]]) return NO;
    return YES;
}

- (BOOL)doesAliasAnyResources:(const id<MTLResource> *)resources count:(NSUInteger)count
{
    for (NSUInteger i = 0; i < count; i++)
        if ([self doesAliasResource:resources[i]]) return YES;
    return NO;
}

// SkyLight WSCompositeDestinationCreateWithMetalTexture queries MTLResourceSPI
// protectionOptions on IOSurface-backed textures (0 = unprotected).
- (NSUInteger)protectionOptions { return 0; }
- (BOOL)isComplete { return YES; }
- (void)waitUntilComplete {}

@end

#pragma mark - NVDMTLBuffer

@implementation NVDMTLBuffer {
    NVDMTLDevice *_nvdDevice;
    nvd_buffer_t *_backendBuffer;
    MTLResourceOptions _options;
    NVDMTLHeap *_heap;
    NVDHeapRange *_range;
    BOOL _aliasable;
}

@synthesize backendBuffer = _backendBuffer;

- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device
                                    length:(NSUInteger)length
                                   options:(MTLResourceOptions)options
                              initialBytes:(nullable const void *)bytes
{
    if (!device)
        return nil;
    self = [super init];
    if (!self)
        return nil;

    _nvdDevice = device;
    _options = options;

    MTLStorageMode mtlMode = (MTLStorageMode)((options & MTLResourceStorageModeMask) >> MTLResourceStorageModeShift);
    nvd_backend_t *backend = device.backend;
    _backendBuffer = backend->ops->buffer_alloc(backend,
                                                length,
                                                nvdStorageModeFromMTL(mtlMode),
                                                bytes);
    if (!_backendBuffer)
        return nil;
    return self;
}

- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device importingSurface:(IOSurfaceRef)surface
{
    nvd_backend_t *backend = device.backend;
    if (!surface || !backend || !backend->ops->buffer_import_iosurface)
        return nil;
    self = [super init];
    if (!self) return nil;
    _nvdDevice = device;
    _options = MTLResourceStorageModeShared;
    _importedSurface = (IOSurfaceRef)CFRetain(surface);
    _backendBuffer = backend->ops->buffer_import_iosurface(backend, IOSurfaceGetID(surface),
        IOSurfaceGetAllocSize(surface), IOSurfaceGetBaseAddress(surface));
    return _backendBuffer ? self : nil;
}

- (nullable instancetype)initWithHeap:(NVDMTLHeap *)heap
                             backing:(NVDMTLBuffer *)backing
                              length:(NSUInteger)length
                               range:(NVDHeapRange *)range
{
    self = [super init];
    if (!self) return nil;
    _nvdDevice = (NVDMTLDevice *)backing.device;
    nvd_backend_t *b = _nvdDevice.backend;
    _backendBuffer = b->ops->buffer_view(b, backing.backendBuffer, range.span.location, length);
    if (!_backendBuffer) return nil;
    _heap = heap;
    _options = heap.resourceOptions;
    _range = range;
    return self;
}

- (id<MTLHeap>)heap { return _heap; }
- (NSRange)storageRange { return NSMakeRange(_range ? _range.span.location : 0, self.length); }
- (MTLBufferSparseTier)sparseBufferTier { return MTLBufferSparseTierNone; }
- (IOSurfaceRef)iosurface { return _importedSurface; }
- (NSUInteger)heapOffset { return _heap.type == MTLHeapTypePlacement ? _range.span.location : 0; }
- (MTLHazardTrackingMode)hazardTrackingMode
{
    return (_options & MTLResourceHazardTrackingModeMask) >> MTLResourceHazardTrackingModeShift;
}

- (BOOL)isAliasable
{
    @synchronized (_heap) { return _aliasable; }
}

- (void)makeAliasable
{
    if (!_heap || _heap.type != MTLHeapTypeAutomatic) return;
    @synchronized (_heap) {
        if (!_aliasable) [_heap releaseRange:_range];
        _aliasable = YES;
    }
}

- (void)dealloc
{
    if (_backendBuffer && _nvdDevice && _nvdDevice.backend) {
        _nvdDevice.backend->ops->buffer_free(_nvdDevice.backend, _backendBuffer);
    }
    _backendBuffer = NULL;
    if (!_aliasable) [_heap releaseRange:_range];
    if (_importedSurface) CFRelease(_importedSurface);
}

- (id<MTLDevice>)device
{
    return _nvdDevice;
}

- (MTLResourceOptions)resourceOptions
{
    return _options;
}

- (MTLStorageMode)storageMode
{
    return (MTLStorageMode)((_options & MTLResourceStorageModeMask) >> MTLResourceStorageModeShift);
}

- (MTLCPUCacheMode)cpuCacheMode
{
    return (MTLCPUCacheMode)((_options & MTLResourceCPUCacheModeMask) >> MTLResourceCPUCacheModeShift);
}

- (void *)contents
{
    nvd_backend_t *backend = _nvdDevice.backend;
    return backend->ops->buffer_cpu_ptr(backend, _backendBuffer);
}

- (NSUInteger)length
{
    nvd_backend_t *backend = _nvdDevice.backend;
    return (NSUInteger)backend->ops->buffer_length(backend, _backendBuffer);
}

- (NSUInteger)allocatedSize
{
    return _range ? _range.span.length : self.length;
}

- (uint64_t)gpuAddress
{
    nvd_backend_t *backend = _nvdDevice.backend;
    return backend->ops->buffer_gpu_va(backend, _backendBuffer);
}

- (void)didModifyRange:(NSRange)range
{
    nvd_backend_t *backend = _nvdDevice.backend;
    backend->ops->buffer_did_modify(backend, _backendBuffer, range.location, range.length);
}

- (nullable id<MTLTexture>)newTextureWithDescriptor:(MTLTextureDescriptor *)descriptor
                                           offset:(NSUInteger)offset
                                      bytesPerRow:(NSUInteger)bytesPerRow
{
    return [[NVDMTLTexture alloc] initWithBuffer:self descriptor:descriptor offset:offset bytesPerRow:bytesPerRow];
}

// MTLBufferSPI on 25G342. QuartzCore +0x24d7fb uses a single 2D image.
// initWithBuffer: validates the pitch, offset and complete backing span.
- (nullable id<MTLTexture>)newLinearTextureWithDescriptor:(MTLTextureDescriptor *)descriptor
    offset:(NSUInteger)offset bytesPerRow:(NSUInteger)pitch bytesPerImage:(NSUInteger)image
{
    if (image && pitch && descriptor.height > image / pitch) return nil;
    return [self newTextureWithDescriptor:descriptor offset:offset bytesPerRow:pitch];
}

// SkyLight +0xc6eb1. As in NVDriver NVMTLResources.mm, use the buffer
// view path for the pitch-linear layouts supported by this driver.
- (nullable id<MTLTexture>)newTiledTextureWithDescriptor:(MTLTextureDescriptor *)descriptor
    offset:(NSUInteger)offset bytesPerRow:(NSUInteger)pitch
{
    return [self newTextureWithDescriptor:descriptor offset:offset bytesPerRow:pitch];
}

@end

#pragma mark - NVDMTLTexture

@implementation NVDMTLTexture {
    NVDMTLDevice *_nvdDevice;
    nvd_texture_t *_backendTexture;
    nvd_nil_layout_t _nilLayout;
    NVDMTLTexture *_parent;
    NSUInteger _baseLevel, _baseSlice;
    MTLTextureSwizzleChannels _swizzle;
    MTLTextureType _textureType;
    MTLPixelFormat _pixelFormat;
    NSUInteger _width;
    NSUInteger _height;
    NSUInteger _depth;
    NSUInteger _mipmapLevelCount;
    NSUInteger _sampleCount;
    NSUInteger _arrayLength;
    MTLTextureUsage _usage;
    BOOL _allowGPUOptimizedContents;
    BOOL _drawable;
    MTLStorageMode _storageMode;
    MTLCPUCacheMode _cpuCacheMode;
    NVDMTLBuffer *_linearBuffer;
    NSUInteger _bufferOffset, _bufferBytesPerRow;
    BOOL _deviceAllocated;
    IOSurfaceRef _surface;
    NSUInteger _surfacePlane;
    OSType _surfaceFormat;
    NSUInteger _surfaceRowPitch;
}

@synthesize backendTexture = _backendTexture;
@synthesize linearBuffer = _linearBuffer;
@synthesize bufferOffset = _bufferOffset;

- (nullable instancetype)initWithHeapBuffer:(NVDMTLBuffer *)buffer
                                descriptor:(MTLTextureDescriptor *)descriptor
                               bytesPerRow:(NSUInteger)pitch
{
    self = [self initWithBuffer:buffer descriptor:descriptor offset:0 bytesPerRow:pitch];
    if (self) _deviceAllocated = YES;
    return self;
}

- (NVDMTLResource *)storageResource
{
    if (_parent) return _parent.storageResource;
    return _linearBuffer ?: self;
}

- (NSRange)storageRange
{
    if (_parent) return _parent.storageRange;
    if (!_linearBuffer) return [super storageRange];
    return NSMakeRange(_linearBuffer.storageRange.location + _bufferOffset, _bufferBytesPerRow * _height);
}

- (id<MTLHeap>)heap { return _linearBuffer.heap; }
- (NSUInteger)heapOffset { return _linearBuffer.heapOffset; }
- (BOOL)isAliasable { return [_linearBuffer isAliasable]; }
- (void)makeAliasable { if (_deviceAllocated && !_parent) [_linearBuffer makeAliasable]; }
- (MTLHazardTrackingMode)hazardTrackingMode { return _linearBuffer.hazardTrackingMode; }
- (MTLResourceOptions)resourceOptions
{
    return (_storageMode << MTLResourceStorageModeShift) | (_cpuCacheMode << MTLResourceCPUCacheModeShift) |
           (self.hazardTrackingMode << MTLResourceHazardTrackingModeShift);
}

- (nullable instancetype)initWithBuffer:(NVDMTLBuffer *)buffer
                              descriptor:(MTLTextureDescriptor *)d
                                  offset:(NSUInteger)offset bytesPerRow:(NSUInteger)pitch
{
    uint32_t bpe = d ? nvd_color_texel_bytes(d.pixelFormat) : 0;
    if (!buffer || !d || !bpe || (!buffer.contents && !(buffer.heap && buffer.storageMode == MTLStorageModePrivate &&
                                               buffer.gpuAddress)) || d.textureType != MTLTextureType2D ||
        !d.width || !d.height || d.width > 16384 || d.height > 16384 ||
        d.depth != 1 || d.arrayLength != 1 || d.mipmapLevelCount != 1 || d.sampleCount != 1 ||
        (offset & 127) || (pitch & 127) || pitch < d.width * bpe || pitch >= (1U << 28) ||
        offset > buffer.length || pitch > (buffer.length - offset) / d.height)
        return nil;
    self = [super init];
    if (!self) return nil;
    _linearBuffer = buffer;
    _nvdDevice = (NVDMTLDevice *)buffer.device;
    _bufferOffset = offset;
    _bufferBytesPerRow = pitch;
    _swizzle = d.swizzle;
    _allowGPUOptimizedContents = d.allowGPUOptimizedContents;
    _textureType = d.textureType; _pixelFormat = d.pixelFormat;
    _width = d.width; _height = d.height; _depth = 1;
    _mipmapLevelCount = 1; _sampleCount = 1; _arrayLength = 1;
    _drawable = [d respondsToSelector:@selector(isDrawable)] && [(id)d isDrawable];
    _usage = d.usage; _storageMode = buffer.storageMode; _cpuCacheMode = buffer.cpuCacheMode;
    _nilLayout.valid = true; _nilLayout.is_linear = true;
    _nilLayout.size_B = pitch * d.height; _nilLayout.align_B = 128;
    _nilLayout.row_stride_B = pitch; _nilLayout.num_levels = 1;
    return self;
}

- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device
                                descriptor:(MTLTextureDescriptor *)d
                                 iosurface:(IOSurfaceRef)surface
                                     plane:(NSUInteger)plane
{
    // IOSurfaceRef.h specifies that *OfPlane(0) also handles packed surfaces.
    NSUInteger count = surface ? IOSurfaceGetPlaneCount(surface) : 0;
    BOOL validPlane = surface && (count ? plane < count : plane == 0);
    OSType format = surface ? IOSurfaceGetPixelFormat(surface) : 0;
    NSUInteger alloc = surface ? IOSurfaceGetAllocSize(surface) : 0;
    NSUInteger bpe = validPlane ? IOSurfaceGetBytesPerElementOfPlane(surface, plane) : 0;
    NSUInteger stride = validPlane ? IOSurfaceGetBytesPerRowOfPlane(surface, plane) : 0;
    const char *failure = NULL;
    const char *detail = "";
    NVDMTLBuffer *buffer = nil;
    if (!device || !d || !surface) failure = "missing input";
    else if (!validPlane) failure = "plane out of range";
    else if (d.textureType != MTLTextureType2D || d.depth != 1 || d.arrayLength != 1 ||
             d.mipmapLevelCount != 1 || d.sampleCount != 1) failure = "texture shape";
    else if (d.storageMode != MTLStorageModeShared && d.storageMode != MTLStorageModeManaged &&
             d.storageMode != MTLStorageModePrivate) failure = "storage mode";
    else if (!d.width || !d.height || d.width > 16384 || d.height > 16384 ||
             d.width != IOSurfaceGetWidthOfPlane(surface, plane) ||
             d.height != IOSurfaceGetHeightOfPlane(surface, plane)) failure = "dimensions";
    else if (!surfaceFormatMatches(format, d.pixelFormat)) failure = "pixel format";
    else if (bpe != nvd_linear_texel_bytes(d.pixelFormat) ||
             IOSurfaceGetElementWidthOfPlane(surface, plane) != 1 ||
             IOSurfaceGetElementHeightOfPlane(surface, plane) != 1) failure = "element layout";
    else if (stride < d.width * bpe) failure = "short row";
    else {
        uintptr_t base = (uintptr_t)IOSurfaceGetBaseAddress(surface);
        uintptr_t start = (uintptr_t)IOSurfaceGetBaseAddressOfPlane(surface, plane);
        NSUInteger row = d.width * bpe;
        // Exclude trailing padding after the last row. Account for the plane
        // offset before checking the span without overflowing pitch * height.
        if (!base || start < base || start - base > alloc) failure = "plane address";
        else if (alloc - (start - base) < row ||
                 d.height - 1 > (alloc - (start - base) - row) / stride) failure = "allocation span";
    }
    if (failure) goto reject;

    // Only exact, read-only, directly representable inputs can bypass staging.
    // Unknown or internal usage may describe a drawable. Publish after the fence.
    NSUInteger pitch = stride;
    if (!count && d.usage == MTLTextureUsageShaderRead && !(pitch & 127) &&
        pitch < (1U << 22) && pitch <= alloc / d.height &&
        format != 'R10k' && format != 'w30r' && format != 'l10r') {
        buffer = [[NVDMTLBuffer alloc] initWithNVDDevice:device importingSurface:surface];
        uint32_t descriptor[8];
        if (buffer && !nvd_nil_linear_texture_descriptor(buffer.gpuAddress, (uint32_t)d.width,
                (uint32_t)d.height, (uint32_t)pitch, d.pixelFormat, descriptor))
            buffer = nil;
    }
    if (!buffer) {
        pitch = (d.width * bpe + 127) & ~(NSUInteger)127;
        buffer = (NVDMTLBuffer *)[device newBufferWithLength:pitch * d.height
            options:MTLResourceStorageModeShared];
        if (!buffer) {
            failure = "staging buffer allocation";
            detail = nvd_rmapi_backend_last_error();
            goto reject;
        }
    }
    if (!buffer.contents) { failure = "CPU mapping"; goto reject; }
    self = [self initWithBuffer:buffer descriptor:d offset:0 bytesPerRow:pitch];
    if (!self) { failure = "linear texture initialization"; goto reject; }
    _surface = (IOSurfaceRef)CFRetain(surface);
    _surfacePlane = plane;
    _surfaceFormat = format;
    _surfaceRowPitch = stride;
    _storageMode = d.storageMode;
    _cpuCacheMode = d.cpuCacheMode;
    return self;

reject:
    {
        static os_log_t log;
        static dispatch_once_t once;
        dispatch_once(&once, ^{ log = os_log_create("org.nvdriver.NVDMetal", "IOSurface"); });
        os_log_error(log, "Rejected %{public}s %{public}s width=%lu height=%lu pixelFormat=%lu "
                     "iosurfaceFormat=0x%08x storageMode=%lu usage=0x%lx plane=%lu planeCount=%lu "
                     "bpe=%lu pitch=%lu allocSize=%lu", failure, detail, d.width, d.height,
                     d.pixelFormat, format, d.storageMode, d.usage, plane, count, bpe, stride, alloc);
        return nil;
    }
}

- (id<MTLBuffer>)buffer { return (_surface || _deviceAllocated) ? nil : _linearBuffer; }
- (NSUInteger)bufferBytesPerRow { return (_surface || _deviceAllocated) ? 0 : _bufferBytesPerRow; }
- (NSUInteger)linearRowPitch { return _bufferBytesPerRow; }
- (IOSurfaceRef)iosurface { return _surface; }
- (NSUInteger)iosurfacePlane { return _surfacePlane; }
- (void *)iosurfaceBaseAddress
{
    return _surface ? IOSurfaceGetBaseAddressOfPlane(_surface, _surfacePlane) : NULL;
}

// The command buffer has locked and checked every output before this copy.
- (void)storeToLockedIOSurface
{
    uint8_t *dest = self.iosurfaceBaseAddress;
    const uint8_t *src = _linearBuffer.contents;
    for (NSUInteger y = 0; y < _height; y++)
        copySurfaceRow(dest + y * _surfaceRowPitch, src + y * _bufferBytesPerRow,
                       _width * self.texelBytes, _surfaceFormat, _pixelFormat, YES);
}

- (BOOL)loadFromIOSurface
{
    if (!_surface || _linearBuffer.importedSurface || ![self transferLinear:MTLRegionMake2D(0, 0, _width, _height)
        level:0 slice:0 bytes:_linearBuffer.contents pitch:_bufferBytesPerRow upload:NO])
        return NO;
    [_linearBuffer didModifyRange:NSMakeRange(_bufferOffset, _bufferBytesPerRow * _height)];
    return YES;
}

// Called once per wrapper under a shared read lock for the surface ID.
- (BOOL)prepareLockedIOSurfaceSource
{
    const uint8_t *base = self.iosurfaceBaseAddress;
    uint8_t *dest = _linearBuffer.contents;
    if (!base || !dest) return NO;
    if (_linearBuffer.importedSurface)
        return dest == base && IOSurfaceGetAllocSize(_surface) == _linearBuffer.length;
    for (NSUInteger y = 0; y < _height; y++)
        copySurfaceRow(dest + y * _bufferBytesPerRow, base + y * _surfaceRowPitch,
                       _width * self.texelBytes, _surfaceFormat, _pixelFormat, NO);
    [_linearBuffer didModifyRange:NSMakeRange(0, _bufferBytesPerRow * _height)];
    return YES;
}

- (BOOL)transferLinear:(MTLRegion)region level:(NSUInteger)level slice:(NSUInteger)slice
                 bytes:(void *)bytes pitch:(NSUInteger)pitch upload:(BOOL)upload
{
    NSUInteger bytesPerPixel = self.texelBytes;
    if (!bytes || !bytesPerPixel || level || slice || region.origin.z || region.size.depth != 1 ||
        region.origin.x > _width || region.size.width > _width - region.origin.x ||
        region.origin.y > _height || region.size.height > _height - region.origin.y ||
        region.size.width > pitch / bytesPerPixel || (region.size.height && pitch > NSUIntegerMax / region.size.height))
        return NO;
    IOSurfaceLockOptions lock = upload ? 0 : kIOSurfaceLockReadOnly;
    if (_surface && IOSurfaceLock(_surface, lock, NULL) != KERN_SUCCESS)
        return NO;
    uint8_t *base = _surface ? self.iosurfaceBaseAddress : _linearBuffer.contents;
    if (base && !_surface) base += _bufferOffset;
    NSUInteger targetPitch = _surface ? _surfaceRowPitch : _bufferBytesPerRow;
    if (base) {
        for (NSUInteger y = 0; y < region.size.height; y++) {
            void *target = base + (region.origin.y + y) * targetPitch + region.origin.x * bytesPerPixel;
            void *source = (uint8_t *)bytes + y * pitch;
            copySurfaceRow(upload ? target : source, upload ? source : target,
                           region.size.width * bytesPerPixel, _surfaceFormat, _pixelFormat, upload);
        }
    }
    if (_surface && IOSurfaceUnlock(_surface, lock, NULL) != KERN_SUCCESS)
        return NO;
    return base != NULL;
}

- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device
                                descriptor:(MTLTextureDescriptor *)descriptor
{
    if (!device || !descriptor || !nvdBytesPerPixel(descriptor.pixelFormat) ||
        !descriptor.width || !descriptor.height || !descriptor.depth || !descriptor.arrayLength ||
        descriptor.width > 16384 || descriptor.height > 16384 || descriptor.depth > 2048 ||
        descriptor.arrayLength > 2048 || !descriptor.mipmapLevelCount || descriptor.mipmapLevelCount > 15 ||
        !descriptor.sampleCount || descriptor.sampleCount > 8 ||
        (descriptor.sampleCount & (descriptor.sampleCount - 1)))
        return nil;
    // RenderBox and CoreImage create render targets through the device factory.
    // Use the existing GPU-backed linear path for the supported single-level
    // color formats. Preserve the descriptor's public storage-mode metadata.
    // The C597 sampler consumes nvd_nil_linear_texture_descriptor. A CPU
    // shadow of a block-linear allocation cannot supply its texture data.
    uint32_t linearBytes = nvd_linear_texel_bytes(descriptor.pixelFormat);
    if (((descriptor.usage & MTLTextureUsageRenderTarget) || device.backend->ops->linear_color_sampling) &&
        descriptor.textureType == MTLTextureType2D && linearBytes &&
        descriptor.depth == 1 && descriptor.arrayLength == 1 &&
        descriptor.mipmapLevelCount == 1 && descriptor.sampleCount == 1 &&
        descriptor.storageMode != MTLStorageModeMemoryless) {
        NSUInteger pitch = (descriptor.width * linearBytes + 127) & ~(NSUInteger)127;
        NVDMTLBuffer *buffer = (NVDMTLBuffer *)[device newBufferWithLength:pitch * descriptor.height
            options:MTLResourceStorageModeShared];
        self = [self initWithBuffer:buffer descriptor:descriptor offset:0 bytesPerRow:pitch];
        if (self) {
            _deviceAllocated = YES;
            _storageMode = descriptor.storageMode;
            _cpuCacheMode = descriptor.cpuCacheMode;
        }
        return self;
    }
    self = [super init];
    if (!self)
        return nil;

    _nvdDevice = device;
    _swizzle = descriptor.swizzle;
    _allowGPUOptimizedContents = descriptor.allowGPUOptimizedContents;
    _textureType = descriptor.textureType;
    _pixelFormat = descriptor.pixelFormat;
    _width = descriptor.width;
    _height = descriptor.height;
    _depth = descriptor.depth;
    _mipmapLevelCount = descriptor.mipmapLevelCount;
    _sampleCount = descriptor.sampleCount;
    _arrayLength = descriptor.arrayLength;
    _drawable = [descriptor respondsToSelector:@selector(isDrawable)] && [(id)descriptor isDrawable];
    _usage = descriptor.usage;
    _storageMode = descriptor.storageMode;
    _cpuCacheMode = descriptor.cpuCacheMode;

    nvd_texture_desc_t desc;
    memset(&desc, 0, sizeof(desc));
    desc.texture_type = (uint32_t)_textureType;
    desc.pixel_format = (uint32_t)_pixelFormat;
    desc.width = (uint32_t)_width;
    desc.height = (uint32_t)_height;
    desc.depth = (uint32_t)_depth;
    desc.mipmap_level_count = (uint32_t)_mipmapLevelCount;
    desc.sample_count = (uint32_t)_sampleCount;
    desc.array_length = (uint32_t)_arrayLength;
    desc.usage = (uint32_t)_usage;
    desc.bytes_per_pixel = nvdBytesPerPixel(_pixelFormat);
    desc.storage_mode = nvdStorageModeFromMTL(_storageMode);

    nvd_backend_t *backend = device.backend;
    _backendTexture = backend->ops->texture_alloc(backend, &desc);
    if (!_backendTexture)
        return nil;

    memset(&_nilLayout, 0, sizeof(_nilLayout));
    if (!backend->ops->texture_get_layout ||
        !backend->ops->texture_get_layout(backend, _backendTexture, &_nilLayout)) {
        (void)nvd_nil_compute_layout(&desc, false, &_nilLayout);
    }
    return self;
}

- (void)dealloc
{
    if (_surface)
        CFRelease(_surface);
    if (!_parent && _backendTexture && _nvdDevice && _nvdDevice.backend) {
        _nvdDevice.backend->ops->texture_free(_nvdDevice.backend, _backendTexture);
    }
    _backendTexture = NULL;
}

- (id<MTLDevice>)device { return _nvdDevice; }
- (MTLTextureType)textureType { return _textureType; }
- (MTLPixelFormat)pixelFormat { return _pixelFormat; }
- (NSUInteger)width { return _width; }
- (NSUInteger)height { return _height; }
- (NSUInteger)depth { return _depth; }
- (NSUInteger)mipmapLevelCount { return _mipmapLevelCount; }
- (NSUInteger)sampleCount { return _sampleCount; }
- (NSUInteger)arrayLength { return _arrayLength; }
- (BOOL)isDrawable { return _drawable; }

// Metal/MTLTexture.h and MTLTextureSPI on 25G342. No sparse tail,
// hardware compression, argument-buffer handles or peer sharing.
- (BOOL)allowGPUOptimizedContents { return _allowGPUOptimizedContents; }
- (BOOL)isCompressed { return NO; }
- (BOOL)isSparse { return NO; }
- (MTLTextureSparseTier)sparseTextureTier { return MTLTextureSparseTierNone; }
- (NSUInteger)sparseSurfaceDefaultValue { return 0; }
- (NSUInteger)firstMipmapInTail { return _mipmapLevelCount; }
- (NSUInteger)tailSizeInBytes { return 0; }
- (NSUInteger)rotation { return 0; }
- (MTLResourceID)gpuResourceID { return (MTLResourceID){0}; }
- (BOOL)isShareable { return NO; }
- (nullable MTLSharedTextureHandle *)newSharedTextureHandle { return nil; }
- (nullable id<MTLTexture>)remoteStorageTexture { return nil; }
- (nullable id<MTLTexture>)newRemoteTextureViewForDevice:(id<MTLDevice>)device
{
    (void)device;
    return nil;
}

// QuartzCore +0x747e3 and SkyLight +0xc59a5. IOSurface sources are
// refreshed under the surface lock at submission (NVDMTLCommandQueue.m).
- (void)didModifyData
{
    if (_linearBuffer && !_surface)
        [_linearBuffer didModifyRange:NSMakeRange(_bufferOffset, _bufferBytesPerRow * _height)];
}

- (MTLTextureUsage)usage { return _usage; }
- (MTLStorageMode)storageMode { return _storageMode; }
- (MTLCPUCacheMode)cpuCacheMode { return _cpuCacheMode; }

- (BOOL)nilLayoutValid { return _nilLayout.valid ? YES : NO; }
- (uint64_t)nilSizeBytes { return _nilLayout.size_B; }
- (uint32_t)nilAlignBytes { return _nilLayout.align_B; }
- (uint16_t)nilTileMode { return _nilLayout.tile_mode; }
- (uint32_t)nilGobHeight { return _nilLayout.gob_height; }
- (uint8_t)nilGobType { return _nilLayout.gob_type; }

- (NSUInteger)allocatedSize
{
    if (_parent) return _parent.allocatedSize;
    if (_deviceAllocated && self.heap) return _linearBuffer.allocatedSize;
    if (_nilLayout.valid)
        return (NSUInteger)_nilLayout.size_B;
    return (NSUInteger)(_width * _height * _depth * (_arrayLength ? _arrayLength : 1) *
                        nvdBytesPerPixel(_pixelFormat));
}

- (id<MTLTexture>)parentTexture { return _parent; }
- (NSUInteger)parentRelativeLevel { return _baseLevel; }
- (NSUInteger)parentRelativeSlice { return _baseSlice; }
- (id<MTLResource>)rootResource { return _parent ? (_parent.rootResource ?: _parent) : self.buffer; }
- (MTLTextureSwizzleChannels)swizzle { return _swizzle; }
- (BOOL)isFramebufferOnly { return NO; }
- (NSUInteger)texelBytes { return nvdBytesPerPixel(_pixelFormat); }
- (NSUInteger)sliceCount
{
    return _arrayLength * ((_textureType == MTLTextureTypeCube || _textureType == MTLTextureTypeCubeArray) ? 6 : 1);
}

- (MTLSize)sizeAtLevel:(NSUInteger)level
{
    if (level >= _mipmapLevelCount) return MTLSizeMake(0, 0, 0);
    return MTLSizeMake(MAX(1UL, _width >> level), MAX(1UL, _height >> level), MAX(1UL, _depth >> level));
}

- (BOOL)validRegion:(MTLRegion)r level:(NSUInteger)level slice:(NSUInteger)slice
{
    MTLSize size = [self sizeAtLevel:level];
    return slice < self.sliceCount && r.size.width && r.size.height && r.size.depth &&
        r.origin.x < size.width && r.size.width <= size.width - r.origin.x &&
        r.origin.y < size.height && r.size.height <= size.height - r.origin.y &&
        r.origin.z < size.depth && r.size.depth <= size.depth - r.origin.z;
}

// MTLTexture.h: slices of cube textures are faces. Keep offsets relative to
// the immediate parent, including for a view of an existing view.
static unsigned textureFamily(MTLTextureType type)
{
    switch (type) {
        case MTLTextureType1D: case MTLTextureType1DArray: return 1;
        case MTLTextureType2D: case MTLTextureType2DArray:
        case MTLTextureTypeCube: case MTLTextureTypeCubeArray: return 2;
        case MTLTextureType2DMultisample: case MTLTextureType2DMultisampleArray: return 4;
        case MTLTextureType3D: return 3;
        default: return 0;
    }
}

static MTLPixelFormat viewFormatGroup(MTLPixelFormat format)
{
    switch (format) {
        case MTLPixelFormatRGBA8Unorm_sRGB: case MTLPixelFormatBGRA8Unorm_sRGB:
        case MTLPixelFormatBGRA8Unorm: case MTLPixelFormatRGBA8Snorm:
        case MTLPixelFormatRGBA8Uint: case MTLPixelFormatRGBA8Sint: return MTLPixelFormatRGBA8Unorm;
        case MTLPixelFormatR8Snorm: case MTLPixelFormatR8Sint: case MTLPixelFormatR8Uint: return MTLPixelFormatR8Unorm;
        case MTLPixelFormatRG8Snorm: case MTLPixelFormatRG8Sint: case MTLPixelFormatRG8Uint: return MTLPixelFormatRG8Unorm;
        case MTLPixelFormatR16Snorm: case MTLPixelFormatR16Sint: case MTLPixelFormatR16Uint:
        case MTLPixelFormatR16Float: return MTLPixelFormatR16Unorm;
        case MTLPixelFormatRG16Snorm: case MTLPixelFormatRG16Sint: case MTLPixelFormatRG16Uint:
        case MTLPixelFormatRG16Float: return MTLPixelFormatRG16Unorm;
        case MTLPixelFormatRGBA16Snorm: case MTLPixelFormatRGBA16Sint: case MTLPixelFormatRGBA16Uint:
        case MTLPixelFormatRGBA16Float: return MTLPixelFormatRGBA16Unorm;
        case MTLPixelFormatRGB10A2Uint: case MTLPixelFormatBGR10A2Unorm:
        case MTLPixelFormatRG11B10Float: case MTLPixelFormatRGB9E5Float: return MTLPixelFormatRGB10A2Unorm;
        case MTLPixelFormatR32Sint: case MTLPixelFormatR32Uint: return MTLPixelFormatR32Float;
        case MTLPixelFormatRG32Sint: case MTLPixelFormatRG32Uint: return MTLPixelFormatRG32Float;
        case MTLPixelFormatRGBA32Sint: case MTLPixelFormatRGBA32Uint: return MTLPixelFormatRGBA32Float;
        case MTLPixelFormatX24_Stencil8: return MTLPixelFormatDepth24Unorm_Stencil8;
        case MTLPixelFormatX32_Stencil8: return MTLPixelFormatDepth32Float_Stencil8;
        default: return format;
    }
}

- (id<MTLTexture>)newTextureViewWithPixelFormat:(MTLPixelFormat)format
{
    return [self newTextureViewWithPixelFormat:format textureType:_textureType
        levels:NSMakeRange(0, _mipmapLevelCount) slices:NSMakeRange(0, self.sliceCount)];
}

- (id<MTLTexture>)newTextureViewWithPixelFormat:(MTLPixelFormat)format textureType:(MTLTextureType)type
                                        levels:(NSRange)levels slices:(NSRange)slices
{
    return [self newTextureViewWithPixelFormat:format textureType:type levels:levels slices:slices swizzle:_swizzle];
}

- (id<MTLTexture>)newTextureViewWithDescriptor:(MTLTextureViewDescriptor *)d
{
    return [self newTextureViewWithPixelFormat:d.pixelFormat textureType:d.textureType
        levels:d.levelRange slices:d.sliceRange swizzle:d.swizzle];
}

- (id<MTLTexture>)newTextureViewWithPixelFormat:(MTLPixelFormat)format textureType:(MTLTextureType)type
                                        levels:(NSRange)levels slices:(NSRange)slices
                                       swizzle:(MTLTextureSwizzleChannels)swizzle
{
    if (!textureFamily(type) || textureFamily(type) != textureFamily(_textureType) ||
        viewFormatGroup(format) != viewFormatGroup(_pixelFormat) ||
        !levels.length || levels.location >= _mipmapLevelCount || levels.length > _mipmapLevelCount - levels.location ||
        !slices.length || slices.location >= self.sliceCount || slices.length > self.sliceCount - slices.location ||
        swizzle.red > MTLTextureSwizzleAlpha || swizzle.green > MTLTextureSwizzleAlpha ||
        swizzle.blue > MTLTextureSwizzleAlpha || swizzle.alpha > MTLTextureSwizzleAlpha)
        return nil;
    MTLSize size = [self sizeAtLevel:levels.location];
    BOOL cube = type == MTLTextureTypeCube || type == MTLTextureTypeCubeArray;
    if (cube && (size.width != size.height || slices.length % 6)) return nil;
    NSUInteger arrays = slices.length / (cube ? 6 : 1);
    if (arrays != 1 && type != MTLTextureType1DArray && type != MTLTextureType2DArray &&
        type != MTLTextureTypeCubeArray) return nil;
    NVDMTLTexture *view = [NVDMTLTexture new];
    if (!view) return nil;
    view->_parent = self;
    view->_baseLevel = levels.location;
    view->_baseSlice = slices.location;
    view->_nvdDevice = _nvdDevice;
    view->_backendTexture = _backendTexture;
    view->_nilLayout = _nilLayout;
    view->_linearBuffer = _linearBuffer;
    view->_bufferOffset = _bufferOffset;
    view->_bufferBytesPerRow = _bufferBytesPerRow;
    view->_deviceAllocated = _deviceAllocated;
    if (_surface) view->_surface = (IOSurfaceRef)CFRetain(_surface);
    view->_surfacePlane = _surfacePlane;
    view->_surfaceFormat = _surfaceFormat;
    view->_surfaceRowPitch = _surfaceRowPitch;
    view->_textureType = type;
    view->_pixelFormat = format;
    view->_swizzle = swizzle;
    view->_allowGPUOptimizedContents = _allowGPUOptimizedContents;
    view->_width = size.width;
    view->_height = size.height;
    view->_depth = size.depth;
    view->_mipmapLevelCount = levels.length;
    view->_sampleCount = _sampleCount;
    view->_arrayLength = arrays;
    view->_usage = _usage;
    view->_storageMode = _storageMode;
    view->_cpuCacheMode = _cpuCacheMode;
    return view;
}

- (BOOL)transfer:(MTLRegion)r level:(NSUInteger)level slice:(NSUInteger)slice
           bytes:(void *)bytes row:(NSUInteger)row image:(NSUInteger)image upload:(BOOL)upload
{
    if (![self validRegion:r level:level slice:slice] || !bytes || _sampleCount != 1) return NO;
    if (_parent)
        return [_parent transfer:r level:_baseLevel + level slice:_baseSlice + slice
                           bytes:bytes row:row image:image upload:upload];
    if (_linearBuffer)
        return [self transferLinear:r level:level slice:slice bytes:bytes pitch:row upload:upload];
    nvd_backend_t *b = _nvdDevice.backend;
    if (upload)
        return b->ops->texture_upload(b, _backendTexture, level, slice, r.origin.x, r.origin.y, r.origin.z,
            r.size.width, r.size.height, r.size.depth, bytes, row, image) == 0;
    return b->ops->texture_download(b, _backendTexture, level, slice, r.origin.x, r.origin.y, r.origin.z,
        r.size.width, r.size.height, r.size.depth, bytes, row, image) == 0;
}

- (void)replaceRegion:(MTLRegion)region
          mipmapLevel:(NSUInteger)level
                slice:(NSUInteger)slice
            withBytes:(const void *)pixelBytes
          bytesPerRow:(NSUInteger)bytesPerRow
        bytesPerImage:(NSUInteger)bytesPerImage
{
    [self transfer:region level:level slice:slice bytes:(void *)pixelBytes
               row:bytesPerRow image:bytesPerImage upload:YES];
}

- (void)replaceRegion:(MTLRegion)region
          mipmapLevel:(NSUInteger)level
            withBytes:(const void *)pixelBytes
          bytesPerRow:(NSUInteger)bytesPerRow
{
    [self replaceRegion:region
            mipmapLevel:level
                  slice:0
              withBytes:pixelBytes
            bytesPerRow:bytesPerRow
          bytesPerImage:0];
}

- (void)getBytes:(void *)pixelBytes
     bytesPerRow:(NSUInteger)bytesPerRow
   bytesPerImage:(NSUInteger)bytesPerImage
      fromRegion:(MTLRegion)region
     mipmapLevel:(NSUInteger)level
           slice:(NSUInteger)slice
{
    [self transfer:region level:level slice:slice bytes:pixelBytes
               row:bytesPerRow image:bytesPerImage upload:NO];
}

- (void)getBytes:(void *)pixelBytes
     bytesPerRow:(NSUInteger)bytesPerRow
      fromRegion:(MTLRegion)region
     mipmapLevel:(NSUInteger)level
{
    [self getBytes:pixelBytes
       bytesPerRow:bytesPerRow
     bytesPerImage:0
        fromRegion:region
       mipmapLevel:level
             slice:0];
}

@end
