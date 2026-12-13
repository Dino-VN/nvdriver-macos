/* SPDX-License-Identifier: MIT
 *
 * NVDMTLArgumentEncoder: Metal 3 Tier 1 & Tier 2 argument buffer encoder
 * and stable 64-bit GPU resource ID assignment for bindless descriptors.
 *
 * Reference: Apple macOS 26.5 SDK Metal/MTLArgumentEncoder.h, MTLArgument.h,
 * MTLDataType.h, and Metal Shading Language Specification Table 2.2/2.3.
 */

#import "NVDMTLMetal3.h"
#import <objc/runtime.h>
#include <stdatomic.h>
#include <string.h>

/* --------------------------------------------------------------------------
 * Stable 64-bit GPU Resource IDs
 * -------------------------------------------------------------------------- */

static _Atomic(uint64_t) gNVDNextResourceID = 0x00010000ULL;
static const void *kNVDResourceIDAssocKey = &kNVDResourceIDAssocKey;

MTLResourceID nvdGetOrAssignResourceID(id _Nullable object)
{
    if (!object)
        return (MTLResourceID){ 0 };
    @synchronized (object) {
        NSNumber *existing = objc_getAssociatedObject(object, kNVDResourceIDAssocKey);
        if (existing)
            return (MTLResourceID){ existing.unsignedLongLongValue };
        uint64_t nextID = atomic_fetch_add_explicit(&gNVDNextResourceID, 1ULL, memory_order_relaxed);
        if (nextID == 0)
            nextID = atomic_fetch_add_explicit(&gNVDNextResourceID, 1ULL, memory_order_relaxed);
        objc_setAssociatedObject(object, kNVDResourceIDAssocKey, @(nextID), OBJC_ASSOCIATION_RETAIN_NONATOMIC);
        return (MTLResourceID){ nextID };
    }
}

static MTLResourceID nvdResourceIDGetterIMP(id self, SEL _cmd)
{
    (void)_cmd;
    return nvdGetOrAssignResourceID(self);
}

/* --------------------------------------------------------------------------
 * MSL DataType size & alignment helpers (MSL Specification Table 2.2 / 2.3)
 * -------------------------------------------------------------------------- */

static inline NSUInteger nvdAlignUp(NSUInteger value, NSUInteger align)
{
    if (align <= 1)
        return value;
    NSUInteger rem = value % align;
    return rem ? (value + (align - rem)) : value;
}

static inline BOOL nvdIsPowerOfTwo(NSUInteger x)
{
    return x != 0 && (x & (x - 1)) == 0;
}

static void nvdDataTypeSizeAndAlign(MTLDataType type, NSUInteger *outSize, NSUInteger *outAlign)
{
    NSUInteger sz = 8;
    NSUInteger al = 8;
    switch (type) {
    case MTLDataTypeNone:
        sz = 0; al = 1; break;
    case MTLDataTypeBool:
    case MTLDataTypeChar:
    case MTLDataTypeUChar:
    case MTLDataTypeR8Unorm:
    case MTLDataTypeR8Snorm:
        sz = 1; al = 1; break;
    case MTLDataTypeBool2:
    case MTLDataTypeChar2:
    case MTLDataTypeUChar2:
    case MTLDataTypeShort:
    case MTLDataTypeUShort:
    case MTLDataTypeHalf:
    case MTLDataTypeBFloat:
    case MTLDataTypeR16Unorm:
    case MTLDataTypeR16Snorm:
    case MTLDataTypeRG8Unorm:
    case MTLDataTypeRG8Snorm:
        sz = 2; al = 2; break;
    case MTLDataTypeBool3:
    case MTLDataTypeBool4:
    case MTLDataTypeChar3:
    case MTLDataTypeChar4:
    case MTLDataTypeUChar3:
    case MTLDataTypeUChar4:
    case MTLDataTypeShort2:
    case MTLDataTypeUShort2:
    case MTLDataTypeHalf2:
    case MTLDataTypeBFloat2:
    case MTLDataTypeInt:
    case MTLDataTypeUInt:
    case MTLDataTypeFloat:
    case MTLDataTypeRG16Unorm:
    case MTLDataTypeRG16Snorm:
    case MTLDataTypeRGBA8Unorm:
    case MTLDataTypeRGBA8Unorm_sRGB:
    case MTLDataTypeRGBA8Snorm:
    case MTLDataTypeRGB10A2Unorm:
    case MTLDataTypeRG11B10Float:
    case MTLDataTypeRGB9E5Float:
        sz = 4; al = 4; break;
    case MTLDataTypeShort3:
    case MTLDataTypeShort4:
    case MTLDataTypeUShort3:
    case MTLDataTypeUShort4:
    case MTLDataTypeHalf3:
    case MTLDataTypeHalf4:
    case MTLDataTypeBFloat3:
    case MTLDataTypeBFloat4:
    case MTLDataTypeInt2:
    case MTLDataTypeUInt2:
    case MTLDataTypeFloat2:
    case MTLDataTypeLong:
    case MTLDataTypeULong:
    case MTLDataTypeRGBA16Unorm:
    case MTLDataTypeRGBA16Snorm:
        sz = 8; al = 8; break;
    case MTLDataTypeInt3:
    case MTLDataTypeInt4:
    case MTLDataTypeUInt3:
    case MTLDataTypeUInt4:
    case MTLDataTypeFloat3:
    case MTLDataTypeFloat4:
    case MTLDataTypeLong2:
    case MTLDataTypeULong2:
        sz = 16; al = 16; break;
    case MTLDataTypeLong3:
    case MTLDataTypeLong4:
    case MTLDataTypeULong3:
    case MTLDataTypeULong4:
        sz = 32; al = 32; break;
    /* Half matrices: C columns of HalfR */
    case MTLDataTypeHalf2x2: sz = 2 * 4;  al = 4; break;
    case MTLDataTypeHalf2x3: sz = 2 * 8;  al = 8; break;
    case MTLDataTypeHalf2x4: sz = 2 * 8;  al = 8; break;
    case MTLDataTypeHalf3x2: sz = 3 * 4;  al = 4; break;
    case MTLDataTypeHalf3x3: sz = 3 * 8;  al = 8; break;
    case MTLDataTypeHalf3x4: sz = 3 * 8;  al = 8; break;
    case MTLDataTypeHalf4x2: sz = 4 * 4;  al = 4; break;
    case MTLDataTypeHalf4x3: sz = 4 * 8;  al = 8; break;
    case MTLDataTypeHalf4x4: sz = 4 * 8;  al = 8; break;
    /* Float matrices: C columns of FloatR */
    case MTLDataTypeFloat2x2: sz = 2 * 8;  al = 8;  break;
    case MTLDataTypeFloat2x3: sz = 2 * 16; al = 16; break;
    case MTLDataTypeFloat2x4: sz = 2 * 16; al = 16; break;
    case MTLDataTypeFloat3x2: sz = 3 * 8;  al = 8;  break;
    case MTLDataTypeFloat3x3: sz = 3 * 16; al = 16; break;
    case MTLDataTypeFloat3x4: sz = 3 * 16; al = 16; break;
    case MTLDataTypeFloat4x2: sz = 4 * 8;  al = 8;  break;
    case MTLDataTypeFloat4x3: sz = 4 * 16; al = 16; break;
    case MTLDataTypeFloat4x4: sz = 4 * 16; al = 16; break;
    /* 64-bit Tier 2 resource handles / pointers */
    case MTLDataTypePointer:
    case MTLDataTypeTexture:
    case MTLDataTypeSampler:
    case MTLDataTypeRenderPipeline:
    case MTLDataTypeComputePipeline:
    case MTLDataTypeIndirectCommandBuffer:
    case MTLDataTypeVisibleFunctionTable:
    case MTLDataTypeIntersectionFunctionTable:
    case MTLDataTypePrimitiveAccelerationStructure:
    case MTLDataTypeInstanceAccelerationStructure:
    case MTLDataTypeDepthStencilState:
    case MTLDataTypeTensor:
    default:
        sz = 8; al = 8; break;
    }
    if (outSize)  *outSize = sz;
    if (outAlign) *outAlign = al;
}

/* --------------------------------------------------------------------------
 * Internal slot descriptor
 * -------------------------------------------------------------------------- */

@interface NVDMTLArgumentSlot : NSObject
@property (nonatomic) NSUInteger index;
@property (nonatomic) NSUInteger offset;
@property (nonatomic) NSUInteger size;
@property (nonatomic) NSUInteger alignment;
@property (nonatomic) MTLDataType dataType;
@property (nonatomic, strong, nullable) MTLStructType *nestedStructType;
@property (nonatomic, copy, nullable) NSArray<MTLArgumentDescriptor *> *nestedDescriptors;
@end

@implementation NVDMTLArgumentSlot
@end

/* --------------------------------------------------------------------------
 * NVDMTLIndirectArgumentBufferLayout (Metal.framework _MTLFunction SPI glue)
 * -------------------------------------------------------------------------- */

@implementation NVDMTLIndirectArgumentBufferLayout {
    NVDMTLDevice *_device;
    MTLStructType *_structType;
    NSUInteger _encodedLength;
    NSUInteger _alignment;
}

@synthesize structType = _structType;
@synthesize encodedLength = _encodedLength;
@synthesize alignment = _alignment;

- (nullable instancetype)initWithStructType:(MTLStructType *)structType device:(NVDMTLDevice *)device
{
    if (!structType || !device)
        return nil;
    self = [super init];
    if (!self)
        return nil;
    _device = device;
    _structType = structType;
    NVDMTLArgumentEncoder *probe = [[NVDMTLArgumentEncoder alloc] initWithDevice:device structType:structType];
    _encodedLength = probe ? probe.encodedLength : 0;
    _alignment = probe ? probe.alignment : 8;
    return self;
}

- (BOOL)bufferLayoutMatchesFrontEndLayout { return YES; }
- (NSUInteger)hashValue { return _structType.hash; }
- (NSUInteger)hashOffset { return 0; }
- (NSUInteger)hashMask { return 0; }
- (NSUInteger)hashSignature { return 0; }
- (void)setStructType:(MTLStructType *)structType withDevice:(id<MTLDevice>)device
{
    (void)device;
    _structType = structType;
}

@end

/* --------------------------------------------------------------------------
 * NVDMTLArgumentEncoder
 * -------------------------------------------------------------------------- */

@implementation NVDMTLArgumentEncoder {
    NVDMTLDevice *_device;
    NSString *_label;
    NSUInteger _encodedLength;
    NSUInteger _alignment;
    NSMutableDictionary<NSNumber *, NVDMTLArgumentSlot *> *_slots;
    id<MTLBuffer> _argumentBuffer;
    NSUInteger _argumentOffset;
}

@synthesize label = _label;

/* Dummy method used only to obtain exact compiler-generated type encoding for MTLResourceID. */
- (MTLResourceID)nvd_resourceIDEncodingTemplate
{
    return (MTLResourceID){ 0 };
}

+ (void)load
{
    Method tmpl = class_getInstanceMethod(self, @selector(nvd_resourceIDEncodingTemplate));
    const char *types = tmpl ? method_getTypeEncoding(tmpl) : "{MTLResourceID=Q}16@0:8";
    const char *classes[] = {
        "NVDMTLTexture",
        "NVDMTLSamplerState",
        "NVDMTLDepthStencilState",
        "NVDMTLRenderPipelineState",
        "NVDMTLComputePipelineState",
    };
    for (size_t i = 0; i < sizeof(classes) / sizeof(classes[0]); i++) {
        Class cls = objc_getClass(classes[i]);
        if (cls) {
            class_replaceMethod(cls, @selector(gpuResourceID), (IMP)nvdResourceIDGetterIMP, types);
        }
    }
}

- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                              arguments:(NSArray<MTLArgumentDescriptor *> *)arguments
{
    if (!device || !arguments)
        return nil;
    self = [super init];
    if (!self)
        return nil;
    _device = device;
    _slots = [NSMutableDictionary dictionaryWithCapacity:arguments.count];

    NSArray<MTLArgumentDescriptor *> *sorted = [arguments sortedArrayUsingComparator:
        ^NSComparisonResult(MTLArgumentDescriptor *a, MTLArgumentDescriptor *b) {
            if (a.index < b.index) return NSOrderedAscending;
            if (a.index > b.index) return NSOrderedDescending;
            return NSOrderedSame;
        }];

    NSUInteger cursor = 0;
    NSUInteger maxAlign = 1;

    for (MTLArgumentDescriptor *desc in sorted) {
        NSUInteger elemSize = 0, elemAlign = 1;
        nvdDataTypeSizeAndAlign(desc.dataType, &elemSize, &elemAlign);
        NSUInteger count = desc.arrayLength ? desc.arrayLength : 1;
        NSUInteger blockAlign = elemAlign;
        if (desc.constantBlockAlignment > blockAlign && nvdIsPowerOfTwo(desc.constantBlockAlignment))
            blockAlign = desc.constantBlockAlignment;

        cursor = nvdAlignUp(cursor, blockAlign);
        if (blockAlign > maxAlign)
            maxAlign = blockAlign;

        NSUInteger stride = nvdAlignUp(elemSize, elemAlign);
        for (NSUInteger k = 0; k < count; k++) {
            NVDMTLArgumentSlot *slot = [[NVDMTLArgumentSlot alloc] init];
            slot.index = desc.index + k;
            slot.offset = cursor + k * stride;
            slot.size = (k == 0 && count > 1 && desc.dataType != MTLDataTypePointer &&
                         desc.dataType != MTLDataTypeTexture && desc.dataType != MTLDataTypeSampler &&
                         desc.dataType != MTLDataTypeRenderPipeline && desc.dataType != MTLDataTypeComputePipeline &&
                         desc.dataType != MTLDataTypeIndirectCommandBuffer &&
                         desc.dataType != MTLDataTypeVisibleFunctionTable &&
                         desc.dataType != MTLDataTypeIntersectionFunctionTable)
                        ? (count * stride) : elemSize;
            slot.alignment = elemAlign;
            slot.dataType = desc.dataType;
            _slots[@(slot.index)] = slot;
        }
        cursor += count * stride;
    }

    if (sorted.count > 0) {
        if (maxAlign < 8)
            maxAlign = 8;
        _alignment = maxAlign;
        _encodedLength = nvdAlignUp(cursor, _alignment);
    } else {
        _alignment = 1;
        _encodedLength = 0;
    }
    return self;
}

- (void)collectStructType:(MTLStructType *)structType
               baseOffset:(NSUInteger)baseOffset
             maxOffsetOut:(NSUInteger *)maxOffset
              maxAlignOut:(NSUInteger *)maxAlign
{
    if (!structType)
        return;
    for (MTLStructMember *member in structType.members) {
        NSUInteger memberOff = baseOffset + member.offset;
        MTLDataType dt = member.dataType;

        if (dt == MTLDataTypeStruct) {
            [self collectStructType:[member structType]
                         baseOffset:memberOff
                       maxOffsetOut:maxOffset
                        maxAlignOut:maxAlign];
            continue;
        }

        if (dt == MTLDataTypeArray) {
            MTLArrayType *arr = [member arrayType];
            if (!arr) continue;
            NSUInteger argStride = arr.argumentIndexStride ? arr.argumentIndexStride : 1;
            NSUInteger elemSize = 0, elemAlign = 1;
            nvdDataTypeSizeAndAlign(arr.elementType, &elemSize, &elemAlign);
            NSUInteger byteStride = arr.stride ? arr.stride : nvdAlignUp(elemSize, elemAlign);
            if (elemAlign > *maxAlign) *maxAlign = elemAlign;
            for (NSUInteger i = 0; i < arr.arrayLength; i++) {
                NSUInteger elemOff = memberOff + i * byteStride;
                if (arr.elementType == MTLDataTypeStruct && [arr elementStructType]) {
                    [self collectStructType:[arr elementStructType]
                                 baseOffset:elemOff
                               maxOffsetOut:maxOffset
                                maxAlignOut:maxAlign];
                } else {
                    NVDMTLArgumentSlot *slot = [[NVDMTLArgumentSlot alloc] init];
                    slot.index = member.argumentIndex + i * argStride;
                    slot.offset = elemOff;
                    slot.size = elemSize ? elemSize : byteStride;
                    slot.alignment = elemAlign;
                    slot.dataType = arr.elementType;
                    MTLPointerType *ptr = [arr elementPointerType];
                    if (ptr && ptr.elementIsArgumentBuffer)
                        slot.nestedStructType = [ptr elementStructType];
                    _slots[@(slot.index)] = slot;
                    if (elemOff + slot.size > *maxOffset)
                        *maxOffset = elemOff + slot.size;
                }
            }
            continue;
        }

        NSUInteger sz = 0, al = 1;
        nvdDataTypeSizeAndAlign(dt, &sz, &al);
        if (al > *maxAlign) *maxAlign = al;

        NVDMTLArgumentSlot *slot = [[NVDMTLArgumentSlot alloc] init];
        slot.index = member.argumentIndex;
        slot.offset = memberOff;
        slot.size = sz;
        slot.alignment = al;
        slot.dataType = dt;
        if (dt == MTLDataTypePointer) {
            MTLPointerType *ptr = [member pointerType];
            if (ptr && ptr.elementIsArgumentBuffer)
                slot.nestedStructType = [ptr elementStructType];
        }
        _slots[@(slot.index)] = slot;
        if (memberOff + sz > *maxOffset)
            *maxOffset = memberOff + sz;
    }
}

- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                             structType:(MTLStructType *)structType
{
    if (!device || !structType)
        return nil;
    self = [super init];
    if (!self)
        return nil;
    _device = device;
    _slots = [NSMutableDictionary dictionary];

    NSUInteger maxOffset = 0;
    NSUInteger maxAlign = 8;
    [self collectStructType:structType baseOffset:0 maxOffsetOut:&maxOffset maxAlignOut:&maxAlign];
    _alignment = maxAlign;
    _encodedLength = nvdAlignUp(maxOffset, _alignment);
    return self;
}

- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                          bufferBinding:(id<MTLBufferBinding>)bufferBinding
{
    if (!device || !bufferBinding)
        return nil;
    MTLStructType *st = bufferBinding.bufferStructType;
    if (!st && bufferBinding.bufferPointerType)
        st = [bufferBinding.bufferPointerType elementStructType];
    if (st)
        return [self initWithDevice:device structType:st];
    /* Fallback: single data type binding */
    MTLArgumentDescriptor *desc = [MTLArgumentDescriptor argumentDescriptor];
    desc.dataType = bufferBinding.bufferDataType != MTLDataTypeNone
                    ? bufferBinding.bufferDataType : MTLDataTypePointer;
    desc.index = 0;
    return [self initWithDevice:device arguments:@[desc]];
}

- (void)setNestedArgumentDescriptors:(NSArray<MTLArgumentDescriptor *> *)descriptors
                       forBufferAtIndex:(NSUInteger)index
{
    NVDMTLArgumentSlot *slot = _slots[@(index)];
    if (slot && slot.dataType == MTLDataTypePointer) {
        slot.nestedDescriptors = [descriptors copy];
    }
}

- (id<MTLDevice>)device { return _device; }
- (NSUInteger)encodedLength { return _encodedLength; }
- (NSUInteger)alignment { return _alignment; }

- (void)setArgumentBuffer:(nullable id<MTLBuffer>)argumentBuffer offset:(NSUInteger)offset
{
    _argumentBuffer = argumentBuffer;
    _argumentOffset = offset;
}

- (void)setArgumentBuffer:(nullable id<MTLBuffer>)argumentBuffer
              startOffset:(NSUInteger)startOffset
             arrayElement:(NSUInteger)arrayElement
{
    _argumentBuffer = argumentBuffer;
    _argumentOffset = startOffset + arrayElement * _encodedLength;
}

- (nullable uint8_t *)writableSlotPointerForIndex:(NSUInteger)index requiredSize:(NSUInteger)reqSize
{
    if (!_argumentBuffer)
        return NULL;
    void *base = _argumentBuffer.contents;
    if (!base)
        return NULL;
    NVDMTLArgumentSlot *slot = _slots[@(index)];
    if (!slot)
        return NULL;
    NSUInteger size = reqSize ? reqSize : slot.size;
    if (_argumentOffset > _argumentBuffer.length)
        return NULL;
    NSUInteger totalOff = _argumentOffset + slot.offset;
    if (totalOff < _argumentOffset || size > _argumentBuffer.length || totalOff > _argumentBuffer.length - size)
        return NULL;
    return (uint8_t *)base + totalOff;
}

- (void)writeUInt64:(uint64_t)value atIndex:(NSUInteger)index
{
    uint8_t *dst = [self writableSlotPointerForIndex:index requiredSize:sizeof(uint64_t)];
    if (!dst)
        return;
    memcpy(dst, &value, sizeof(uint64_t));
    if (_argumentBuffer.storageMode == MTLStorageModeManaged) {
        NVDMTLArgumentSlot *slot = _slots[@(index)];
        [_argumentBuffer didModifyRange:NSMakeRange(_argumentOffset + slot.offset, sizeof(uint64_t))];
    }
}

- (void)setBuffer:(nullable id<MTLBuffer>)buffer offset:(NSUInteger)offset atIndex:(NSUInteger)index
{
    uint64_t gpuAddr = 0;
    if (buffer) {
        if ([buffer respondsToSelector:@selector(gpuAddress)])
            gpuAddr = buffer.gpuAddress + (uint64_t)offset;
        else
            gpuAddr = (uint64_t)(uintptr_t)buffer.contents + (uint64_t)offset;
    }
    [self writeUInt64:gpuAddr atIndex:index];
}

- (void)setBuffers:(const id<MTLBuffer> __nullable [__nonnull])buffers
           offsets:(const NSUInteger [__nonnull])offsets
         withRange:(NSRange)range
{
    if (!buffers || !offsets)
        return;
    for (NSUInteger i = 0; i < range.length; i++) {
        [self setBuffer:buffers[i] offset:offsets[i] atIndex:range.location + i];
    }
}

- (void)setTexture:(nullable id<MTLTexture>)texture atIndex:(NSUInteger)index
{
    uint64_t resID = texture ? texture.gpuResourceID._impl : 0ULL;
    [self writeUInt64:resID atIndex:index];
}

- (void)setTextures:(const id<MTLTexture> __nullable [__nonnull])textures withRange:(NSRange)range
{
    if (!textures)
        return;
    for (NSUInteger i = 0; i < range.length; i++) {
        [self setTexture:textures[i] atIndex:range.location + i];
    }
}

- (void)setSamplerState:(nullable id<MTLSamplerState>)sampler atIndex:(NSUInteger)index
{
    uint64_t resID = sampler ? sampler.gpuResourceID._impl : 0ULL;
    [self writeUInt64:resID atIndex:index];
}

- (void)setSamplerStates:(const id<MTLSamplerState> __nullable [__nonnull])samplers withRange:(NSRange)range
{
    if (!samplers)
        return;
    for (NSUInteger i = 0; i < range.length; i++) {
        [self setSamplerState:samplers[i] atIndex:range.location + i];
    }
}

- (void *)constantDataAtIndex:(NSUInteger)index
{
    return [self writableSlotPointerForIndex:index requiredSize:0];
}

- (void)setRenderPipelineState:(nullable id<MTLRenderPipelineState>)pipeline atIndex:(NSUInteger)index
{
    uint64_t resID = pipeline ? pipeline.gpuResourceID._impl : 0ULL;
    [self writeUInt64:resID atIndex:index];
}

- (void)setRenderPipelineStates:(const id<MTLRenderPipelineState> __nullable [__nonnull])pipelines
                      withRange:(NSRange)range
{
    if (!pipelines)
        return;
    for (NSUInteger i = 0; i < range.length; i++) {
        [self setRenderPipelineState:pipelines[i] atIndex:range.location + i];
    }
}

- (void)setComputePipelineState:(nullable id<MTLComputePipelineState>)pipeline atIndex:(NSUInteger)index
{
    uint64_t resID = pipeline ? pipeline.gpuResourceID._impl : 0ULL;
    [self writeUInt64:resID atIndex:index];
}

- (void)setComputePipelineStates:(const id<MTLComputePipelineState> __nullable [__nonnull])pipelines
                       withRange:(NSRange)range
{
    if (!pipelines)
        return;
    for (NSUInteger i = 0; i < range.length; i++) {
        [self setComputePipelineState:pipelines[i] atIndex:range.location + i];
    }
}

- (void)setIndirectCommandBuffer:(nullable id<MTLIndirectCommandBuffer>)indirectCommandBuffer
                         atIndex:(NSUInteger)index
{
    uint64_t resID = indirectCommandBuffer ? indirectCommandBuffer.gpuResourceID._impl : 0ULL;
    [self writeUInt64:resID atIndex:index];
}

- (void)setIndirectCommandBuffers:(const id<MTLIndirectCommandBuffer> __nullable [__nonnull])buffers
                        withRange:(NSRange)range
{
    if (!buffers)
        return;
    for (NSUInteger i = 0; i < range.length; i++) {
        [self setIndirectCommandBuffer:buffers[i] atIndex:range.location + i];
    }
}

- (void)setVisibleFunctionTable:(nullable id<MTLVisibleFunctionTable>)visibleFunctionTable
                        atIndex:(NSUInteger)index
{
    uint64_t resID = visibleFunctionTable ? visibleFunctionTable.gpuResourceID._impl : 0ULL;
    [self writeUInt64:resID atIndex:index];
}

- (void)setVisibleFunctionTables:(const id<MTLVisibleFunctionTable> __nullable [__nonnull])visibleFunctionTables
                       withRange:(NSRange)range
{
    if (!visibleFunctionTables)
        return;
    for (NSUInteger i = 0; i < range.length; i++) {
        [self setVisibleFunctionTable:visibleFunctionTables[i] atIndex:range.location + i];
    }
}

- (void)setIntersectionFunctionTable:(nullable id<MTLIntersectionFunctionTable>)intersectionFunctionTable
                             atIndex:(NSUInteger)index
{
    uint64_t resID = intersectionFunctionTable ? intersectionFunctionTable.gpuResourceID._impl : 0ULL;
    [self writeUInt64:resID atIndex:index];
}

- (void)setIntersectionFunctionTables:(const id<MTLIntersectionFunctionTable> __nullable [__nonnull])tables
                            withRange:(NSRange)range
{
    if (!tables)
        return;
    for (NSUInteger i = 0; i < range.length; i++) {
        [self setIntersectionFunctionTable:tables[i] atIndex:range.location + i];
    }
}

- (void)setAccelerationStructure:(nullable id<MTLAccelerationStructure>)accelerationStructure
                         atIndex:(NSUInteger)index
{
    uint64_t resID = accelerationStructure ? accelerationStructure.gpuResourceID._impl : 0ULL;
    [self writeUInt64:resID atIndex:index];
}

- (void)setDepthStencilState:(nullable id<MTLDepthStencilState>)depthStencilState
                     atIndex:(NSUInteger)index
{
    uint64_t resID = 0ULL;
    if (depthStencilState && [depthStencilState respondsToSelector:@selector(gpuResourceID)])
        resID = depthStencilState.gpuResourceID._impl;
    [self writeUInt64:resID atIndex:index];
}

- (void)setDepthStencilStates:(const id<MTLDepthStencilState> __nullable [__nonnull])depthStencilStates
                    withRange:(NSRange)range
{
    if (!depthStencilStates)
        return;
    for (NSUInteger i = 0; i < range.length; i++) {
        [self setDepthStencilState:depthStencilStates[i] atIndex:range.location + i];
    }
}

- (nullable id<MTLArgumentEncoder>)newArgumentEncoderForBufferAtIndex:(NSUInteger)index
{
    NVDMTLArgumentSlot *slot = _slots[@(index)];
    if (!slot || slot.dataType != MTLDataTypePointer)
        return nil;
    if (slot.nestedStructType)
        return [[NVDMTLArgumentEncoder alloc] initWithDevice:_device structType:slot.nestedStructType];
    if (slot.nestedDescriptors)
        return [[NVDMTLArgumentEncoder alloc] initWithDevice:_device arguments:slot.nestedDescriptors];
    return nil;
}

@end

/* --------------------------------------------------------------------------
 * NVDMTLFunction (NVDMTLArgumentEncoder)
 * Provides newArgumentEncoderWithBufferIndex:[:reflection:] for offline
 * NVDMTLFunction instances without modifying NVDMTLPipeline.m.
 * -------------------------------------------------------------------------- */

#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wobjc-protocol-method-implementation"

@implementation NVDMTLFunction (NVDMTLArgumentEncoder)

- (id<MTLArgumentEncoder>)newArgumentEncoderWithBufferIndex:(NSUInteger)bufferIndex
{
    return [self newArgumentEncoderWithBufferIndex:bufferIndex reflection:nil];
}

- (id<MTLArgumentEncoder>)newArgumentEncoderWithBufferIndex:(NSUInteger)bufferIndex
                                                 reflection:(MTLAutoreleasedArgument _Nullable * _Nullable)reflection
{
    if (reflection)
        *reflection = nil;
    if (bufferIndex >= NVD_MAX_BUFFER_BINDINGS)
        return nil;
    if (![self.device isKindOfClass:[NVDMTLDevice class]])
        return nil;
    NVDMTLDevice *dev = (NVDMTLDevice *)self.device;
    /* Offline stub functions have no embedded Metal reflection metadata; return
     * a minimal valid Tier 2 argument encoder with a pointer slot at index 0. */
    MTLArgumentDescriptor *desc = [MTLArgumentDescriptor argumentDescriptor];
    desc.dataType = MTLDataTypePointer;
    desc.index = 0;
    return [[NVDMTLArgumentEncoder alloc] initWithDevice:dev arguments:@[desc]];
}

@end

#pragma clang diagnostic pop
