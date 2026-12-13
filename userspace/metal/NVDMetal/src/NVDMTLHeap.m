/* SPDX-License-Identifier: MIT
 * Metal SDK MTLHeap.h and MTLResource.h. Each heap owns one ordinary
 * backend buffer. Only children retain the heap, never the reverse.
 */
#import "NVDMTLPrivate.h"

@implementation NVDHeapRange
@end

// Driver policy. RM allocates 4 KiB pages (rmapi_gpu_alloc), and our
// pitch-linear texture path in NVDMTLResources.m needs 128-byte rows.
enum { HeapPage = 4096, ResourceAlignment = 256 };

static NSUInteger roundUp(NSUInteger n, NSUInteger alignment)
{
    return (n + alignment - 1) & ~(alignment - 1);
}

static BOOL supportedOptions(MTLResourceOptions opts)
{
    MTLStorageMode storage = (opts & MTLResourceStorageModeMask) >> MTLResourceStorageModeShift;
    MTLCPUCacheMode cache = (opts & MTLResourceCPUCacheModeMask) >> MTLResourceCPUCacheModeShift;
    MTLHazardTrackingMode hazard =
        (opts & MTLResourceHazardTrackingModeMask) >> MTLResourceHazardTrackingModeShift;
    // Shared RM mappings use cached system memory. Tracked heaps are not
    // implemented, and managed or memoryless storage cannot be backed here.
    if (opts & ~(MTLResourceStorageModeMask | MTLResourceCPUCacheModeMask | MTLResourceHazardTrackingModeMask))
        return NO;
    return (storage == MTLStorageModePrivate || storage == MTLStorageModeShared) &&
           (cache == MTLCPUCacheModeDefaultCache ||
            (storage == MTLStorageModePrivate && cache == MTLCPUCacheModeWriteCombined)) &&
           (hazard == MTLHazardTrackingModeDefault || hazard == MTLHazardTrackingModeUntracked);
}

static NSUInteger rowPitch(MTLTextureDescriptor *d)
{
    return roundUp(d.width * 4, 128);
}

@implementation NVDMTLHeap {
    NVDMTLBuffer *_backing;
    NSMutableArray<NVDHeapRange *> *_ranges;
    MTLHeapType _type;
    MTLPurgeableState _state;
    NSString *_label;
}

@synthesize label = _label;

+ (MTLSizeAndAlign)bufferLayout:(NSUInteger)length options:(MTLResourceOptions)options limit:(NSUInteger)limit
{
    if (!length || !supportedOptions(options) || length > limit || length > NSUIntegerMax - (ResourceAlignment - 1))
        return (MTLSizeAndAlign){0};
    NSUInteger size = roundUp(length, ResourceAlignment);
    return size <= limit ? (MTLSizeAndAlign){size, ResourceAlignment} : (MTLSizeAndAlign){0};
}

+ (MTLSizeAndAlign)textureLayout:(MTLTextureDescriptor *)d limit:(NSUInteger)limit
{
    if (!d || d.textureType != MTLTextureType2D || !d.width || !d.height ||
        d.width > 16384 || d.height > 16384 || d.depth != 1 || d.arrayLength != 1 ||
        d.mipmapLevelCount != 1 || d.sampleCount != 1 ||
        (d.pixelFormat != MTLPixelFormatRGBA8Unorm && d.pixelFormat != MTLPixelFormatBGRA8Unorm) ||
        (d.usage & ~(MTLTextureUsageShaderRead | MTLTextureUsageRenderTarget | MTLTextureUsagePixelFormatView)))
        return (MTLSizeAndAlign){0};
    return [self bufferLayout:rowPitch(d) * d.height options:d.resourceOptions limit:limit];
}

- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device descriptor:(MTLHeapDescriptor *)d
{
    self = [super init];
    if (!self || !d || !device || !device.backend->ops->buffer_view ||
        (d.type != MTLHeapTypeAutomatic && d.type != MTLHeapTypePlacement) ||
        !supportedOptions(d.resourceOptions) || !d.size || d.size > device.maxBufferLength ||
        d.size > NSUIntegerMax - (HeapPage - 1))
        return nil;
    NSUInteger size = roundUp(d.size, HeapPage);
    if (size > device.maxBufferLength) return nil;
    _type = d.type;
    _state = MTLPurgeableStateNonVolatile;
    _ranges = [NSMutableArray new];
    _backing = (NVDMTLBuffer *)[device newBufferWithLength:size
        options:d.resourceOptions | MTLResourceHazardTrackingModeUntracked];
    return _backing ? self : nil;
}

- (id<MTLDevice>)device { return _backing.device; }
- (MTLStorageMode)storageMode { return _backing.storageMode; }
- (MTLCPUCacheMode)cpuCacheMode { return _backing.cpuCacheMode; }
- (MTLHazardTrackingMode)hazardTrackingMode { return MTLHazardTrackingModeUntracked; }
- (MTLResourceOptions)resourceOptions { return _backing.resourceOptions; }
- (MTLHeapType)type { return _type; }
- (NSUInteger)size { return _backing.length; }
- (NSUInteger)allocatedSize { return _backing.allocatedSize; }
- (NSUInteger)currentAllocatedSize { return _backing.allocatedSize; }

- (MTLPurgeableState)setPurgeableState:(MTLPurgeableState)state
{
    @synchronized (self) {
        MTLPurgeableState old = _state;
        // The backing remains resident even when purge is permitted.
        if (state == MTLPurgeableStateVolatile || state == MTLPurgeableStateNonVolatile ||
            state == MTLPurgeableStateEmpty)
            _state = state;
        return old;
    }
}

- (NSUInteger)usedSize
{
    @synchronized (self) {
        // Placement allows overlapping allocations. Count each byte once.
        NSUInteger used = 0, end = 0;
        for (NVDHeapRange *r in _ranges) {
            NSRange span = r.span;
            if (NSMaxRange(span) > end) {
                used += NSMaxRange(span) - MAX(end, span.location);
                end = NSMaxRange(span);
            }
        }
        return used;
    }
}

- (NSUInteger)maxAvailableSizeWithAlignment:(NSUInteger)alignment
{
    if (!alignment) alignment = 1;
    if (alignment & (alignment - 1)) return 0;
    @synchronized (self) {
        NSUInteger largest = 0, start = 0;
        for (NVDHeapRange *r in _ranges) {
            NSRange span = r.span;
            if (span.location > start) largest = MAX(largest, span.location - start);
            start = MAX(start, roundUp(NSMaxRange(span), alignment));
        }
        return self.size > start ? MAX(largest, self.size - start) : largest;
    }
}

- (void)releaseRange:(NVDHeapRange *)range
{
    @synchronized (self) {
        [_ranges removeObjectIdenticalTo:range];
    }
}

- (nullable NVDMTLBuffer *)newView:(NSUInteger)length options:(MTLResourceOptions)options
                             layout:(MTLSizeAndAlign)layout offset:(NSUInteger)offset
{
    if (!layout.size || (options | MTLResourceHazardTrackingModeUntracked) != self.resourceOptions)
        return nil;
    @synchronized (self) {
        NSUInteger index = 0;
        for (NVDHeapRange *r in _ranges) {
            NSRange span = r.span;
            if (_type == MTLHeapTypeAutomatic) {
                if (span.location >= offset && layout.size <= span.location - offset) break;
                offset = NSMaxRange(span);
            } else if (span.location > offset) break;
            index++;
        }
        if (offset % layout.align || offset > self.size || layout.size > self.size - offset)
            return nil;
        NVDHeapRange *range = [NVDHeapRange new];
        range.span = NSMakeRange(offset, layout.size);
        NVDMTLBuffer *view = [[NVDMTLBuffer alloc] initWithHeap:self backing:_backing length:length range:range];
        if (view) [_ranges insertObject:range atIndex:index];
        return view;
    }
}

- (nullable id<MTLBuffer>)newBufferWithLength:(NSUInteger)length options:(MTLResourceOptions)options
{
    if (_type != MTLHeapTypeAutomatic) return nil;
    return [self newView:length options:options
                  layout:[self.device heapBufferSizeAndAlignWithLength:length options:options] offset:0];
}

- (nullable id<MTLBuffer>)newBufferWithLength:(NSUInteger)length options:(MTLResourceOptions)options
                                       offset:(NSUInteger)offset
{
    if (_type != MTLHeapTypePlacement) return nil;
    return [self newView:length options:options
                  layout:[self.device heapBufferSizeAndAlignWithLength:length options:options] offset:offset];
}

- (nullable id<MTLTexture>)newLinearTexture:(MTLTextureDescriptor *)d offset:(NSUInteger)offset
{
    MTLSizeAndAlign layout = [self.device heapTextureSizeAndAlignWithDescriptor:d];
    if (!layout.size) return nil;
    NVDMTLBuffer *buffer = [self newView:layout.size options:d.resourceOptions layout:layout offset:offset];
    if (!buffer) return nil;
    return [[NVDMTLTexture alloc] initWithHeapBuffer:buffer descriptor:d bytesPerRow:rowPitch(d)];
}

- (nullable id<MTLTexture>)newTextureWithDescriptor:(MTLTextureDescriptor *)d
{
    return _type == MTLHeapTypeAutomatic ? [self newLinearTexture:d offset:0] : nil;
}

- (nullable id<MTLTexture>)newTextureWithDescriptor:(MTLTextureDescriptor *)d offset:(NSUInteger)offset
{
    return _type == MTLHeapTypePlacement ? [self newLinearTexture:d offset:offset] : nil;
}

- (id<MTLAccelerationStructure>)newAccelerationStructureWithSize:(NSUInteger)size { return nil; }
- (id<MTLAccelerationStructure>)newAccelerationStructureWithSize:(NSUInteger)size offset:(NSUInteger)o { return nil; }
- (id<MTLAccelerationStructure>)newAccelerationStructureWithDescriptor:(MTLAccelerationStructureDescriptor *)d
{ return nil; }
- (id<MTLAccelerationStructure>)newAccelerationStructureWithDescriptor:(MTLAccelerationStructureDescriptor *)d
                                                                offset:(NSUInteger)o
{ return nil; }
@end
