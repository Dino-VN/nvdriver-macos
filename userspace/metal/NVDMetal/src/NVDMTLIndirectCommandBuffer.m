/* SPDX-License-Identifier: MIT
 *
 * NVDMTLIndirectCommandBuffer: Metal 3 indirect command buffer, render and
 * compute indirect command encoders, blit ICB operations, and replay hooks
 * on NVDMTLRenderCommandEncoder / NVDMTLComputeCommandEncoder.
 *
 * Reference: Apple macOS 26.5 SDK Metal/MTLIndirectCommandBuffer.h and
 * Metal/MTLIndirectCommandEncoder.h.
 */

#import "NVDMTLMetal3.h"
#include <string.h>

static const MTLIndirectCommandType kNVDRenderICBMask =
    MTLIndirectCommandTypeDraw |
    MTLIndirectCommandTypeDrawIndexed |
    MTLIndirectCommandTypeDrawPatches |
    MTLIndirectCommandTypeDrawIndexedPatches |
    MTLIndirectCommandTypeDrawMeshThreadgroups |
    MTLIndirectCommandTypeDrawMeshThreads;

static const MTLIndirectCommandType kNVDComputeICBMask =
    MTLIndirectCommandTypeConcurrentDispatch |
    MTLIndirectCommandTypeConcurrentDispatchThreads;

/* --------------------------------------------------------------------------
 * Internal Command Slots (ARC-managed so buffers & pipelines stay valid)
 * -------------------------------------------------------------------------- */

@interface NVDMTLIndirectRenderSlot : NSObject <NSCopying>
@property (nonatomic) BOOL hasCommand;
@property (nonatomic) BOOL isIndexed;
@property (nonatomic) BOOL hasBarrier;
@property (nonatomic, strong, nullable) id<MTLRenderPipelineState> pipelineState;

@property (nonatomic) MTLPrimitiveType primitiveType;
@property (nonatomic) NSUInteger vertexStart;
@property (nonatomic) NSUInteger vertexCount;
@property (nonatomic) NSUInteger instanceCount;
@property (nonatomic) NSUInteger baseInstance;

@property (nonatomic) NSUInteger indexCount;
@property (nonatomic) MTLIndexType indexType;
@property (nonatomic, strong, nullable) id<MTLBuffer> indexBuffer;
@property (nonatomic) NSUInteger indexBufferOffset;
@property (nonatomic) NSInteger baseVertex;

/* macOS 26 optional state overrides */
@property (nonatomic) BOOL hasDepthStencilState;
@property (nonatomic, strong, nullable) id<MTLDepthStencilState> depthStencilState;
@property (nonatomic) BOOL hasDepthBias;
@property (nonatomic) float depthBias;
@property (nonatomic) float depthSlopeScale;
@property (nonatomic) float depthClamp;
@property (nonatomic) BOOL hasDepthClipMode;
@property (nonatomic) MTLDepthClipMode depthClipMode;
@property (nonatomic) BOOL hasCullMode;
@property (nonatomic) MTLCullMode cullMode;
@property (nonatomic) BOOL hasFrontFacingWinding;
@property (nonatomic) MTLWinding frontFacingWinding;
@property (nonatomic) BOOL hasTriangleFillMode;
@property (nonatomic) MTLTriangleFillMode triangleFillMode;

- (void)setVertexBuffer:(nullable id<MTLBuffer>)buffer offset:(NSUInteger)offset stride:(NSUInteger)stride atIndex:(NSUInteger)index;
- (void)setFragmentBuffer:(nullable id<MTLBuffer>)buffer offset:(NSUInteger)offset atIndex:(NSUInteger)index;
- (void)applyBuffersToEncoder:(id<MTLRenderCommandEncoder>)encoder;
- (void)reset;
@end

@implementation NVDMTLIndirectRenderSlot {
    id<MTLBuffer> _vertexBuffers[NVD_MAX_BUFFER_BINDINGS];
    NSUInteger _vertexOffsets[NVD_MAX_BUFFER_BINDINGS];
    NSUInteger _vertexStrides[NVD_MAX_BUFFER_BINDINGS];
    uint32_t _vertexBufferMask;

    id<MTLBuffer> _fragmentBuffers[NVD_MAX_BUFFER_BINDINGS];
    NSUInteger _fragmentOffsets[NVD_MAX_BUFFER_BINDINGS];
    uint32_t _fragmentBufferMask;
}

- (void)setVertexBuffer:(nullable id<MTLBuffer>)buffer offset:(NSUInteger)offset stride:(NSUInteger)stride atIndex:(NSUInteger)index
{
    if (index >= NVD_MAX_BUFFER_BINDINGS)
        return;
    _vertexBuffers[index] = buffer;
    _vertexOffsets[index] = offset;
    _vertexStrides[index] = stride;
    if (buffer)
        _vertexBufferMask |= (1u << index);
    else
        _vertexBufferMask &= ~(1u << index);
}

- (void)setFragmentBuffer:(nullable id<MTLBuffer>)buffer offset:(NSUInteger)offset atIndex:(NSUInteger)index
{
    if (index >= NVD_MAX_BUFFER_BINDINGS)
        return;
    _fragmentBuffers[index] = buffer;
    _fragmentOffsets[index] = offset;
    if (buffer)
        _fragmentBufferMask |= (1u << index);
    else
        _fragmentBufferMask &= ~(1u << index);
}

- (void)applyBuffersToEncoder:(id<MTLRenderCommandEncoder>)encoder
{
    for (uint32_t m = _vertexBufferMask; m; m &= m - 1) {
        unsigned i = (unsigned)__builtin_ctz(m);
        [encoder setVertexBuffer:_vertexBuffers[i] offset:_vertexOffsets[i] atIndex:i];
    }
    for (uint32_t m = _fragmentBufferMask; m; m &= m - 1) {
        unsigned i = (unsigned)__builtin_ctz(m);
        [encoder setFragmentBuffer:_fragmentBuffers[i] offset:_fragmentOffsets[i] atIndex:i];
    }
}

- (void)reset
{
    _hasCommand = NO;
    _isIndexed = NO;
    _hasBarrier = NO;
    _pipelineState = nil;
    _indexBuffer = nil;
    _primitiveType = MTLPrimitiveTypeTriangle;
    _vertexStart = 0;
    _vertexCount = 0;
    _instanceCount = 0;
    _baseInstance = 0;
    _indexCount = 0;
    _indexType = MTLIndexTypeUInt16;
    _indexBufferOffset = 0;
    _baseVertex = 0;
    _hasDepthStencilState = NO;
    _depthStencilState = nil;
    _hasDepthBias = NO;
    _hasDepthClipMode = NO;
    _hasCullMode = NO;
    _hasFrontFacingWinding = NO;
    _hasTriangleFillMode = NO;
    for (unsigned i = 0; i < NVD_MAX_BUFFER_BINDINGS; i++) {
        _vertexBuffers[i] = nil;
        _vertexOffsets[i] = 0;
        _vertexStrides[i] = MTLAttributeStrideStatic;
        _fragmentBuffers[i] = nil;
        _fragmentOffsets[i] = 0;
    }
    _vertexBufferMask = 0;
    _fragmentBufferMask = 0;
}

- (id)copyWithZone:(NSZone *)zone
{
    NVDMTLIndirectRenderSlot *c = [[[self class] allocWithZone:zone] init];
    c.hasCommand = _hasCommand;
    c.isIndexed = _isIndexed;
    c.hasBarrier = _hasBarrier;
    c.pipelineState = _pipelineState;
    c.primitiveType = _primitiveType;
    c.vertexStart = _vertexStart;
    c.vertexCount = _vertexCount;
    c.instanceCount = _instanceCount;
    c.baseInstance = _baseInstance;
    c.indexCount = _indexCount;
    c.indexType = _indexType;
    c.indexBuffer = _indexBuffer;
    c.indexBufferOffset = _indexBufferOffset;
    c.baseVertex = _baseVertex;
    c.hasDepthStencilState = _hasDepthStencilState;
    c.depthStencilState = _depthStencilState;
    c.hasDepthBias = _hasDepthBias;
    c.depthBias = _depthBias;
    c.depthSlopeScale = _depthSlopeScale;
    c.depthClamp = _depthClamp;
    c.hasDepthClipMode = _hasDepthClipMode;
    c.depthClipMode = _depthClipMode;
    c.hasCullMode = _hasCullMode;
    c.cullMode = _cullMode;
    c.hasFrontFacingWinding = _hasFrontFacingWinding;
    c.frontFacingWinding = _frontFacingWinding;
    c.hasTriangleFillMode = _hasTriangleFillMode;
    c.triangleFillMode = _triangleFillMode;
    for (unsigned i = 0; i < NVD_MAX_BUFFER_BINDINGS; i++) {
        if (_vertexBufferMask & (1u << i))
            [c setVertexBuffer:_vertexBuffers[i] offset:_vertexOffsets[i] stride:_vertexStrides[i] atIndex:i];
        if (_fragmentBufferMask & (1u << i))
            [c setFragmentBuffer:_fragmentBuffers[i] offset:_fragmentOffsets[i] atIndex:i];
    }
    return c;
}

@end

@interface NVDMTLIndirectComputeSlot : NSObject <NSCopying>
@property (nonatomic) BOOL hasCommand;
@property (nonatomic) BOOL isDispatchThreads;
@property (nonatomic) BOOL hasBarrier;
@property (nonatomic, strong, nullable) id<MTLComputePipelineState> pipelineState;

@property (nonatomic) MTLSize threadgroupsPerGrid;
@property (nonatomic) MTLSize threadsPerGrid;
@property (nonatomic) MTLSize threadsPerThreadgroup;

@property (nonatomic) BOOL hasStageInRegion;
@property (nonatomic) MTLRegion stageInRegion;
@property (nonatomic) NSUInteger imageblockWidth;
@property (nonatomic) NSUInteger imageblockHeight;

- (void)setKernelBuffer:(nullable id<MTLBuffer>)buffer offset:(NSUInteger)offset stride:(NSUInteger)stride atIndex:(NSUInteger)index;
- (void)setThreadgroupMemoryLength:(NSUInteger)length atIndex:(NSUInteger)index;
- (void)applyStateToEncoder:(id<MTLComputeCommandEncoder>)encoder inheritBuffers:(BOOL)inheritBuffers;
- (void)reset;
@end

@implementation NVDMTLIndirectComputeSlot {
    id<MTLBuffer> _kernelBuffers[NVD_MAX_BUFFER_BINDINGS];
    NSUInteger _kernelOffsets[NVD_MAX_BUFFER_BINDINGS];
    NSUInteger _kernelStrides[NVD_MAX_BUFFER_BINDINGS];
    uint32_t _kernelBufferMask;

    NSUInteger _tgMemLengths[NVD_MAX_THREADGROUP_MEM_BINDINGS];
    uint32_t _tgMemMask;
}

- (void)setKernelBuffer:(nullable id<MTLBuffer>)buffer offset:(NSUInteger)offset stride:(NSUInteger)stride atIndex:(NSUInteger)index
{
    if (index >= NVD_MAX_BUFFER_BINDINGS)
        return;
    _kernelBuffers[index] = buffer;
    _kernelOffsets[index] = offset;
    _kernelStrides[index] = stride;
    if (buffer)
        _kernelBufferMask |= (1u << index);
    else
        _kernelBufferMask &= ~(1u << index);
}

- (void)setThreadgroupMemoryLength:(NSUInteger)length atIndex:(NSUInteger)index
{
    if (index >= NVD_MAX_THREADGROUP_MEM_BINDINGS)
        return;
    _tgMemLengths[index] = length;
    _tgMemMask |= (1u << index);
}

- (void)applyStateToEncoder:(id<MTLComputeCommandEncoder>)encoder inheritBuffers:(BOOL)inheritBuffers
{
    if (!inheritBuffers) {
        for (uint32_t m = _kernelBufferMask; m; m &= m - 1) {
            unsigned i = (unsigned)__builtin_ctz(m);
            [encoder setBuffer:_kernelBuffers[i] offset:_kernelOffsets[i] atIndex:i];
        }
    }
    for (uint32_t m = _tgMemMask; m; m &= m - 1) {
        unsigned i = (unsigned)__builtin_ctz(m);
        [encoder setThreadgroupMemoryLength:_tgMemLengths[i] atIndex:i];
    }
    if (_hasStageInRegion && [encoder respondsToSelector:@selector(setStageInRegion:)]) {
        [encoder setStageInRegion:_stageInRegion];
    }
}

- (void)reset
{
    _hasCommand = NO;
    _isDispatchThreads = NO;
    _hasBarrier = NO;
    _pipelineState = nil;
    _threadgroupsPerGrid = MTLSizeMake(0, 0, 0);
    _threadsPerGrid = MTLSizeMake(0, 0, 0);
    _threadsPerThreadgroup = MTLSizeMake(0, 0, 0);
    _hasStageInRegion = NO;
    _stageInRegion = MTLRegionMake3D(0, 0, 0, 0, 0, 0);
    _imageblockWidth = 0;
    _imageblockHeight = 0;
    for (unsigned i = 0; i < NVD_MAX_BUFFER_BINDINGS; i++) {
        _kernelBuffers[i] = nil;
        _kernelOffsets[i] = 0;
        _kernelStrides[i] = MTLAttributeStrideStatic;
    }
    _kernelBufferMask = 0;
    memset(_tgMemLengths, 0, sizeof(_tgMemLengths));
    _tgMemMask = 0;
}

- (id)copyWithZone:(NSZone *)zone
{
    NVDMTLIndirectComputeSlot *c = [[[self class] allocWithZone:zone] init];
    c.hasCommand = _hasCommand;
    c.isDispatchThreads = _isDispatchThreads;
    c.hasBarrier = _hasBarrier;
    c.pipelineState = _pipelineState;
    c.threadgroupsPerGrid = _threadgroupsPerGrid;
    c.threadsPerGrid = _threadsPerGrid;
    c.threadsPerThreadgroup = _threadsPerThreadgroup;
    c.hasStageInRegion = _hasStageInRegion;
    c.stageInRegion = _stageInRegion;
    c.imageblockWidth = _imageblockWidth;
    c.imageblockHeight = _imageblockHeight;
    for (unsigned i = 0; i < NVD_MAX_BUFFER_BINDINGS; i++) {
        if (_kernelBufferMask & (1u << i))
            [c setKernelBuffer:_kernelBuffers[i] offset:_kernelOffsets[i] stride:_kernelStrides[i] atIndex:i];
    }
    for (unsigned i = 0; i < NVD_MAX_THREADGROUP_MEM_BINDINGS; i++) {
        if (_tgMemMask & (1u << i))
            [c setThreadgroupMemoryLength:_tgMemLengths[i] atIndex:i];
    }
    return c;
}

@end

/* --------------------------------------------------------------------------
 * NVDMTLIndirectRenderCommand & NVDMTLIndirectComputeCommand
 * -------------------------------------------------------------------------- */

@interface NVDMTLIndirectRenderCommand : NSObject <MTLIndirectRenderCommand>
- (instancetype)initWithICB:(NVDMTLIndirectCommandBuffer *)icb slot:(NVDMTLIndirectRenderSlot *)slot;
@end

@implementation NVDMTLIndirectRenderCommand {
    NVDMTLIndirectCommandBuffer *_icb;
    NVDMTLIndirectRenderSlot *_slot;
}

- (instancetype)initWithICB:(NVDMTLIndirectCommandBuffer *)icb slot:(NVDMTLIndirectRenderSlot *)slot
{
    self = [super init];
    if (self) {
        _icb = icb;
        _slot = slot;
    }
    return self;
}

- (void)setRenderPipelineState:(id<MTLRenderPipelineState>)pipelineState
{
    if (_icb.icbDescriptor.inheritPipelineState)
        return;
    if (pipelineState && pipelineState.device != _icb.device)
        return;
    @synchronized (_icb) {
        _slot.pipelineState = pipelineState;
    }
}

- (void)setVertexBuffer:(id<MTLBuffer>)buffer offset:(NSUInteger)offset atIndex:(NSUInteger)index
{
    [self setVertexBuffer:buffer offset:offset attributeStride:MTLAttributeStrideStatic atIndex:index];
}

- (void)setVertexBuffer:(id<MTLBuffer>)buffer
                 offset:(NSUInteger)offset
        attributeStride:(NSUInteger)stride
                atIndex:(NSUInteger)index
{
    if (_icb.icbDescriptor.inheritBuffers)
        return;
    NSUInteger limit = _icb.icbDescriptor.maxVertexBufferBindCount;
    if (limit > NVD_MAX_BUFFER_BINDINGS) limit = NVD_MAX_BUFFER_BINDINGS;
    if (index >= limit)
        return;
    if (buffer && buffer.device != _icb.device)
        return;
    @synchronized (_icb) {
        [_slot setVertexBuffer:buffer offset:offset stride:stride atIndex:index];
    }
}

- (void)setFragmentBuffer:(id<MTLBuffer>)buffer offset:(NSUInteger)offset atIndex:(NSUInteger)index
{
    if (_icb.icbDescriptor.inheritBuffers)
        return;
    NSUInteger limit = _icb.icbDescriptor.maxFragmentBufferBindCount;
    if (limit > NVD_MAX_BUFFER_BINDINGS) limit = NVD_MAX_BUFFER_BINDINGS;
    if (index >= limit)
        return;
    if (buffer && buffer.device != _icb.device)
        return;
    @synchronized (_icb) {
        [_slot setFragmentBuffer:buffer offset:offset atIndex:index];
    }
}

- (void)drawPrimitives:(MTLPrimitiveType)primitiveType
           vertexStart:(NSUInteger)vertexStart
           vertexCount:(NSUInteger)vertexCount
         instanceCount:(NSUInteger)instanceCount
          baseInstance:(NSUInteger)baseInstance
{
    if (!(_icb.icbDescriptor.commandTypes & MTLIndirectCommandTypeDraw))
        return;
    @synchronized (_icb) {
        _slot.hasCommand = YES;
        _slot.isIndexed = NO;
        _slot.primitiveType = primitiveType;
        _slot.vertexStart = vertexStart;
        _slot.vertexCount = vertexCount;
        _slot.instanceCount = instanceCount;
        _slot.baseInstance = baseInstance;
    }
}

- (void)drawIndexedPrimitives:(MTLPrimitiveType)primitiveType
                   indexCount:(NSUInteger)indexCount
                    indexType:(MTLIndexType)indexType
                  indexBuffer:(id<MTLBuffer>)indexBuffer
            indexBufferOffset:(NSUInteger)indexBufferOffset
                instanceCount:(NSUInteger)instanceCount
                   baseVertex:(NSInteger)baseVertex
                 baseInstance:(NSUInteger)baseInstance
{
    if (!(_icb.icbDescriptor.commandTypes & MTLIndirectCommandTypeDrawIndexed))
        return;
    if (!indexBuffer || indexBuffer.device != _icb.device)
        return;
    @synchronized (_icb) {
        _slot.hasCommand = YES;
        _slot.isIndexed = YES;
        _slot.primitiveType = primitiveType;
        _slot.indexCount = indexCount;
        _slot.indexType = indexType;
        _slot.indexBuffer = indexBuffer;
        _slot.indexBufferOffset = indexBufferOffset;
        _slot.instanceCount = instanceCount;
        _slot.baseVertex = baseVertex;
        _slot.baseInstance = baseInstance;
    }
}

- (void)setBarrier
{
    @synchronized (_icb) { _slot.hasBarrier = YES; }
}

- (void)clearBarrier
{
    @synchronized (_icb) { _slot.hasBarrier = NO; }
}

- (void)setDepthStencilState:(nullable id<MTLDepthStencilState>)depthStencilState
{
    @synchronized (_icb) {
        _slot.hasDepthStencilState = YES;
        _slot.depthStencilState = depthStencilState;
    }
}

- (void)setDepthBias:(float)depthBias slopeScale:(float)slopeScale clamp:(float)clamp
{
    @synchronized (_icb) {
        _slot.hasDepthBias = YES;
        _slot.depthBias = depthBias;
        _slot.depthSlopeScale = slopeScale;
        _slot.depthClamp = clamp;
    }
}

- (void)setDepthClipMode:(MTLDepthClipMode)depthClipMode
{
    @synchronized (_icb) {
        _slot.hasDepthClipMode = YES;
        _slot.depthClipMode = depthClipMode;
    }
}

- (void)setCullMode:(MTLCullMode)cullMode
{
    @synchronized (_icb) {
        _slot.hasCullMode = YES;
        _slot.cullMode = cullMode;
    }
}

- (void)setFrontFacingWinding:(MTLWinding)frontFacingWinding
{
    @synchronized (_icb) {
        _slot.hasFrontFacingWinding = YES;
        _slot.frontFacingWinding = frontFacingWinding;
    }
}

- (void)setTriangleFillMode:(MTLTriangleFillMode)fillMode
{
    @synchronized (_icb) {
        _slot.hasTriangleFillMode = YES;
        _slot.triangleFillMode = fillMode;
    }
}

- (void)setObjectThreadgroupMemoryLength:(NSUInteger)length atIndex:(NSUInteger)index
{
    (void)length; (void)index;
}

- (void)setObjectBuffer:(id<MTLBuffer>)buffer offset:(NSUInteger)offset atIndex:(NSUInteger)index
{
    (void)buffer; (void)offset; (void)index;
}

- (void)setMeshBuffer:(id<MTLBuffer>)buffer offset:(NSUInteger)offset atIndex:(NSUInteger)index
{
    (void)buffer; (void)offset; (void)index;
}

- (void)drawMeshThreadgroups:(MTLSize)threadgroupsPerGrid
 threadsPerObjectThreadgroup:(MTLSize)threadsPerObjectThreadgroup
   threadsPerMeshThreadgroup:(MTLSize)threadsPerMeshThreadgroup
{
    (void)threadgroupsPerGrid; (void)threadsPerObjectThreadgroup; (void)threadsPerMeshThreadgroup;
}

- (void)drawMeshThreads:(MTLSize)threadsPerGrid
threadsPerObjectThreadgroup:(MTLSize)threadsPerObjectThreadgroup
  threadsPerMeshThreadgroup:(MTLSize)threadsPerMeshThreadgroup
{
    (void)threadsPerGrid; (void)threadsPerObjectThreadgroup; (void)threadsPerMeshThreadgroup;
}

- (void)reset
{
    @synchronized (_icb) {
        [_slot reset];
    }
}

@end

@interface NVDMTLIndirectComputeCommand : NSObject <MTLIndirectComputeCommand>
- (instancetype)initWithICB:(NVDMTLIndirectCommandBuffer *)icb slot:(NVDMTLIndirectComputeSlot *)slot;
@end

@implementation NVDMTLIndirectComputeCommand {
    NVDMTLIndirectCommandBuffer *_icb;
    NVDMTLIndirectComputeSlot *_slot;
}

- (instancetype)initWithICB:(NVDMTLIndirectCommandBuffer *)icb slot:(NVDMTLIndirectComputeSlot *)slot
{
    self = [super init];
    if (self) {
        _icb = icb;
        _slot = slot;
    }
    return self;
}

- (void)setComputePipelineState:(id<MTLComputePipelineState>)pipelineState
{
    if (_icb.icbDescriptor.inheritPipelineState)
        return;
    if (pipelineState && pipelineState.device != _icb.device)
        return;
    @synchronized (_icb) {
        _slot.pipelineState = pipelineState;
    }
}

- (void)setKernelBuffer:(id<MTLBuffer>)buffer offset:(NSUInteger)offset atIndex:(NSUInteger)index
{
    [self setKernelBuffer:buffer offset:offset attributeStride:MTLAttributeStrideStatic atIndex:index];
}

- (void)setKernelBuffer:(id<MTLBuffer>)buffer
                 offset:(NSUInteger)offset
        attributeStride:(NSUInteger)stride
                atIndex:(NSUInteger)index
{
    if (_icb.icbDescriptor.inheritBuffers)
        return;
    NSUInteger limit = _icb.icbDescriptor.maxKernelBufferBindCount;
    if (limit > NVD_MAX_BUFFER_BINDINGS) limit = NVD_MAX_BUFFER_BINDINGS;
    if (index >= limit)
        return;
    if (buffer && buffer.device != _icb.device)
        return;
    @synchronized (_icb) {
        [_slot setKernelBuffer:buffer offset:offset stride:stride atIndex:index];
    }
}

- (void)concurrentDispatchThreadgroups:(MTLSize)threadgroupsPerGrid
                 threadsPerThreadgroup:(MTLSize)threadsPerThreadgroup
{
    if (!(_icb.icbDescriptor.commandTypes & MTLIndirectCommandTypeConcurrentDispatch))
        return;
    @synchronized (_icb) {
        _slot.hasCommand = YES;
        _slot.isDispatchThreads = NO;
        _slot.threadgroupsPerGrid = threadgroupsPerGrid;
        _slot.threadsPerThreadgroup = threadsPerThreadgroup;
    }
}

- (void)concurrentDispatchThreads:(MTLSize)threadsPerGrid
            threadsPerThreadgroup:(MTLSize)threadsPerThreadgroup
{
    if (!(_icb.icbDescriptor.commandTypes & MTLIndirectCommandTypeConcurrentDispatchThreads))
        return;
    @synchronized (_icb) {
        _slot.hasCommand = YES;
        _slot.isDispatchThreads = YES;
        _slot.threadsPerGrid = threadsPerGrid;
        _slot.threadsPerThreadgroup = threadsPerThreadgroup;
    }
}

- (void)setBarrier
{
    @synchronized (_icb) { _slot.hasBarrier = YES; }
}

- (void)clearBarrier
{
    @synchronized (_icb) { _slot.hasBarrier = NO; }
}

- (void)setThreadgroupMemoryLength:(NSUInteger)length atIndex:(NSUInteger)index
{
    NSUInteger limit = NVD_MAX_THREADGROUP_MEM_BINDINGS;
    if (@available(macOS 14.0, *)) {
        if (_icb.icbDescriptor.maxKernelThreadgroupMemoryBindCount < limit)
            limit = _icb.icbDescriptor.maxKernelThreadgroupMemoryBindCount;
    }
    if (index >= limit)
        return;
    @synchronized (_icb) {
        [_slot setThreadgroupMemoryLength:length atIndex:index];
    }
}

- (void)setStageInRegion:(MTLRegion)region
{
    @synchronized (_icb) {
        _slot.hasStageInRegion = YES;
        _slot.stageInRegion = region;
    }
}

- (void)setImageblockWidth:(NSUInteger)width height:(NSUInteger)height
{
    @synchronized (_icb) {
        _slot.imageblockWidth = width;
        _slot.imageblockHeight = height;
    }
}

- (void)reset
{
    @synchronized (_icb) {
        [_slot reset];
    }
}

@end

/* --------------------------------------------------------------------------
 * NVDMTLIndirectCommandBuffer
 * -------------------------------------------------------------------------- */

@implementation NVDMTLIndirectCommandBuffer {
    NVDMTLDevice *_device;
    MTLIndirectCommandBufferDescriptor *_icbDescriptor;
    NSUInteger _size;
    MTLResourceOptions _resourceOptions;
    BOOL _isCompute;
    NSMutableArray *_slots; /* NVDMTLIndirectRenderSlot or NVDMTLIndirectComputeSlot */
}

@synthesize icbDescriptor = _icbDescriptor;

- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                             descriptor:(MTLIndirectCommandBufferDescriptor *)descriptor
                        maxCommandCount:(NSUInteger)maxCount
                                options:(MTLResourceOptions)options
{
    if (!device || !descriptor || maxCount == 0)
        return nil;

    MTLIndirectCommandType types = descriptor.commandTypes;
    BOOL hasRender = (types & kNVDRenderICBMask) != 0;
    BOOL hasCompute = (types & kNVDComputeICBMask) != 0;
    /* Metal spec: compute dispatch command types cannot be mixed with render command types. */
    if ((!hasRender && !hasCompute) || (hasRender && hasCompute))
        return nil;

    self = [super init];
    if (!self)
        return nil;

    _device = device;
    _icbDescriptor = [descriptor copy];
    _size = maxCount;
    _resourceOptions = options;
    _isCompute = hasCompute;
    _slots = [NSMutableArray arrayWithCapacity:maxCount];
    for (NSUInteger i = 0; i < maxCount; i++) {
        id slot = _isCompute ? [[NVDMTLIndirectComputeSlot alloc] init]
                             : [[NVDMTLIndirectRenderSlot alloc] init];
        [_slots addObject:slot];
    }
    return self;
}

- (id<MTLDevice>)device { return _device; }
- (NSUInteger)size { return _size; }
- (MTLResourceID)gpuResourceID { return nvdGetOrAssignResourceID(self); }

- (MTLStorageMode)storageMode
{
    return (MTLStorageMode)((_resourceOptions & MTLResourceStorageModeMask) >> MTLResourceStorageModeShift);
}

- (MTLCPUCacheMode)cpuCacheMode
{
    return (MTLCPUCacheMode)((_resourceOptions & MTLResourceCPUCacheModeMask) >> MTLResourceCPUCacheModeShift);
}

- (MTLHazardTrackingMode)hazardTrackingMode
{
    return (MTLHazardTrackingMode)((_resourceOptions & MTLResourceHazardTrackingModeMask) >> MTLResourceHazardTrackingModeShift);
}

- (MTLResourceOptions)resourceOptions { return _resourceOptions; }
- (NSUInteger)allocatedSize { return _size * 512; }
- (nullable id<MTLHeap>)heap { return nil; }
- (NSUInteger)heapOffset { return 0; }
- (void)makeAliasable {}
- (BOOL)isAliasable { return NO; }
- (BOOL)isComplete { return YES; }
- (void)waitUntilComplete {}

- (void)resetWithRange:(NSRange)range
{
    if (range.location >= _size || range.length == 0)
        return;
    NSUInteger end = range.location + range.length;
    if (end > _size)
        end = _size;
    @synchronized (self) {
        for (NSUInteger i = range.location; i < end; i++) {
            [_slots[i] reset];
        }
    }
}

- (id<MTLIndirectRenderCommand>)indirectRenderCommandAtIndex:(NSUInteger)commandIndex
{
    if (_isCompute || commandIndex >= _size)
        return (id<MTLIndirectRenderCommand>)nil;
    return [[NVDMTLIndirectRenderCommand alloc] initWithICB:self slot:_slots[commandIndex]];
}

- (id<MTLIndirectComputeCommand>)indirectComputeCommandAtIndex:(NSUInteger)commandIndex
{
    if (!_isCompute || commandIndex >= _size)
        return (id<MTLIndirectComputeCommand>)nil;
    return [[NVDMTLIndirectComputeCommand alloc] initWithICB:self slot:_slots[commandIndex]];
}

- (void)replayRenderCommandsInRange:(NSRange)range
                          onEncoder:(id<MTLRenderCommandEncoder>)encoder
{
    if (_isCompute || !encoder || range.length == 0 || range.location >= _size)
        return;
    NSUInteger end = range.location + range.length;
    if (end > _size)
        end = _size;

    NSArray<NVDMTLIndirectRenderSlot *> *snapshot = nil;
    @synchronized (self) {
        NSMutableArray *arr = [NSMutableArray arrayWithCapacity:end - range.location];
        for (NSUInteger i = range.location; i < end; i++)
            [arr addObject:[_slots[i] copy]];
        snapshot = arr;
    }

    for (NVDMTLIndirectRenderSlot *slot in snapshot) {
        if (!slot.hasCommand)
            continue;
        if (slot.hasBarrier) {
            [encoder memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures
                                afterStages:MTLRenderStageFragment
                               beforeStages:MTLRenderStageVertex];
        }
        if (!_icbDescriptor.inheritPipelineState && slot.pipelineState)
            [encoder setRenderPipelineState:slot.pipelineState];
        if (!_icbDescriptor.inheritBuffers)
            [slot applyBuffersToEncoder:encoder];
        if (slot.hasDepthStencilState)
            [encoder setDepthStencilState:slot.depthStencilState];
        if (slot.hasDepthBias)
            [encoder setDepthBias:slot.depthBias slopeScale:slot.depthSlopeScale clamp:slot.depthClamp];
        if (slot.hasDepthClipMode)
            [encoder setDepthClipMode:slot.depthClipMode];
        if (slot.hasCullMode)
            [encoder setCullMode:slot.cullMode];
        if (slot.hasFrontFacingWinding)
            [encoder setFrontFacingWinding:slot.frontFacingWinding];
        if (slot.hasTriangleFillMode)
            [encoder setTriangleFillMode:slot.triangleFillMode];

        if (slot.isIndexed) {
            if (!slot.indexBuffer)
                continue;
            [encoder drawIndexedPrimitives:slot.primitiveType
                                indexCount:slot.indexCount
                                 indexType:slot.indexType
                               indexBuffer:slot.indexBuffer
                         indexBufferOffset:slot.indexBufferOffset
                             instanceCount:slot.instanceCount
                                baseVertex:slot.baseVertex
                              baseInstance:slot.baseInstance];
        } else {
            [encoder drawPrimitives:slot.primitiveType
                        vertexStart:slot.vertexStart
                        vertexCount:slot.vertexCount
                      instanceCount:slot.instanceCount
                       baseInstance:slot.baseInstance];
        }
    }
}

- (void)replayComputeCommandsInRange:(NSRange)range
                           onEncoder:(id<MTLComputeCommandEncoder>)encoder
{
    if (!_isCompute || !encoder || range.length == 0 || range.location >= _size)
        return;
    NSUInteger end = range.location + range.length;
    if (end > _size)
        end = _size;

    NSArray<NVDMTLIndirectComputeSlot *> *snapshot = nil;
    @synchronized (self) {
        NSMutableArray *arr = [NSMutableArray arrayWithCapacity:end - range.location];
        for (NSUInteger i = range.location; i < end; i++)
            [arr addObject:[_slots[i] copy]];
        snapshot = arr;
    }

    for (NVDMTLIndirectComputeSlot *slot in snapshot) {
        if (slot.hasBarrier)
            [encoder memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
        if (!slot.hasCommand)
            continue;
        if (!_icbDescriptor.inheritPipelineState && slot.pipelineState)
            [encoder setComputePipelineState:slot.pipelineState];
        [slot applyStateToEncoder:encoder inheritBuffers:_icbDescriptor.inheritBuffers];
        if (slot.isDispatchThreads) {
            [encoder dispatchThreads:slot.threadsPerGrid
               threadsPerThreadgroup:slot.threadsPerThreadgroup];
        } else {
            [encoder dispatchThreadgroups:slot.threadgroupsPerGrid
                    threadsPerThreadgroup:slot.threadsPerThreadgroup];
        }
    }
}

- (BOOL)copyRange:(NSRange)sourceRange
            toICB:(NVDMTLIndirectCommandBuffer *)destination
 destinationIndex:(NSUInteger)destinationIndex
{
    if (!destination || destination->_isCompute != _isCompute || destination->_device != _device)
        return NO;
    if (sourceRange.location > _size || sourceRange.length > _size - sourceRange.location)
        return NO;
    if (destinationIndex > destination->_size || sourceRange.length > destination->_size - destinationIndex)
        return NO;
    if (sourceRange.length == 0)
        return YES;

    NSMutableArray *copies = [NSMutableArray arrayWithCapacity:sourceRange.length];
    @synchronized (self) {
        for (NSUInteger i = 0; i < sourceRange.length; i++)
            [copies addObject:[_slots[sourceRange.location + i] copy]];
    }
    @synchronized (destination) {
        for (NSUInteger i = 0; i < sourceRange.length; i++)
            destination->_slots[destinationIndex + i] = copies[i];
    }
    return YES;
}

@end

/* --------------------------------------------------------------------------
 * Encoder categories for ICB execution & blit operations
 * (avoids modifying NVDMTLEncoders.m)
 * -------------------------------------------------------------------------- */

static BOOL nvdReadIndirectExecutionRange(id<MTLBuffer> indirectBuffer,
                                          NSUInteger indirectBufferOffset,
                                          NSRange *outRange)
{
    if (!indirectBuffer || !indirectBuffer.contents)
        return NO;
    if (indirectBufferOffset > indirectBuffer.length ||
        sizeof(MTLIndirectCommandBufferExecutionRange) > indirectBuffer.length - indirectBufferOffset)
        return NO;
    MTLIndirectCommandBufferExecutionRange execRange;
    memcpy(&execRange, (const uint8_t *)indirectBuffer.contents + indirectBufferOffset, sizeof(execRange));
    *outRange = NSMakeRange(execRange.location, execRange.length);
    return YES;
}

#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wobjc-protocol-method-implementation"

@implementation NVDMTLRenderCommandEncoder (NVDMTLIndirectCommandBuffer)

- (void)executeCommandsInBuffer:(id<MTLIndirectCommandBuffer>)indirectCommandBuffer
                      withRange:(NSRange)executionRange
{
    NVDMTLCommandBuffer *cb = nvdEncoderCommandBuffer(self);
    if (![indirectCommandBuffer isKindOfClass:[NVDMTLIndirectCommandBuffer class]] ||
        indirectCommandBuffer.device != self.device) {
        [cb rejectEncoding];
        return;
    }
    NVDMTLIndirectCommandBuffer *icb = (NVDMTLIndirectCommandBuffer *)indirectCommandBuffer;
    if (executionRange.location > icb.size || executionRange.length > icb.size - executionRange.location) {
        [cb rejectEncoding];
        return;
    }
    [cb retainResourceIfNeeded:icb];
    [icb replayRenderCommandsInRange:executionRange onEncoder:self];
}

- (void)executeCommandsInBuffer:(id<MTLIndirectCommandBuffer>)indirectCommandBuffer
                 indirectBuffer:(id<MTLBuffer>)indirectRangeBuffer
           indirectBufferOffset:(NSUInteger)indirectBufferOffset
{
    NVDMTLCommandBuffer *cb = nvdEncoderCommandBuffer(self);
    NSRange range = NSMakeRange(0, 0);
    if (!nvdReadIndirectExecutionRange(indirectRangeBuffer, indirectBufferOffset, &range)) {
        [cb rejectEncoding];
        return;
    }
    [cb retainResourceIfNeeded:indirectRangeBuffer];
    [self executeCommandsInBuffer:indirectCommandBuffer withRange:range];
}

@end

@implementation NVDMTLComputeCommandEncoder (NVDMTLIndirectCommandBuffer)

- (void)executeCommandsInBuffer:(id<MTLIndirectCommandBuffer>)indirectCommandBuffer
                      withRange:(NSRange)executionRange
{
    NVDMTLCommandBuffer *cb = nvdEncoderCommandBuffer(self);
    if (![indirectCommandBuffer isKindOfClass:[NVDMTLIndirectCommandBuffer class]] ||
        indirectCommandBuffer.device != self.device) {
        [cb rejectEncoding];
        return;
    }
    NVDMTLIndirectCommandBuffer *icb = (NVDMTLIndirectCommandBuffer *)indirectCommandBuffer;
    if (executionRange.location > icb.size || executionRange.length > icb.size - executionRange.location) {
        [cb rejectEncoding];
        return;
    }
    [cb retainResourceIfNeeded:icb];
    [icb replayComputeCommandsInRange:executionRange onEncoder:self];
}

- (void)executeCommandsInBuffer:(id<MTLIndirectCommandBuffer>)indirectCommandBuffer
                 indirectBuffer:(id<MTLBuffer>)indirectRangeBuffer
           indirectBufferOffset:(NSUInteger)indirectBufferOffset
{
    NVDMTLCommandBuffer *cb = nvdEncoderCommandBuffer(self);
    NSRange range = NSMakeRange(0, 0);
    if (!nvdReadIndirectExecutionRange(indirectRangeBuffer, indirectBufferOffset, &range)) {
        [cb rejectEncoding];
        return;
    }
    [cb retainResourceIfNeeded:indirectRangeBuffer];
    [self executeCommandsInBuffer:indirectCommandBuffer withRange:range];
}

@end

@implementation NVDMTLBlitCommandEncoder (NVDMTLIndirectCommandBuffer)

- (void)resetCommandsInBuffer:(id<MTLIndirectCommandBuffer>)buffer withRange:(NSRange)range
{
    NVDMTLCommandBuffer *cb = nvdEncoderCommandBuffer(self);
    if (![buffer isKindOfClass:[NVDMTLIndirectCommandBuffer class]] || buffer.device != self.device) {
        [cb rejectEncoding];
        return;
    }
    NVDMTLIndirectCommandBuffer *icb = (NVDMTLIndirectCommandBuffer *)buffer;
    if (range.location > icb.size || range.length > icb.size - range.location) {
        [cb rejectEncoding];
        return;
    }
    [cb retainResourceIfNeeded:icb];
    if (cb) {
        [cb appendTransfer:^BOOL {
            [icb resetWithRange:range];
            return YES;
        }];
    } else {
        [icb resetWithRange:range];
    }
}

- (void)copyIndirectCommandBuffer:(id<MTLIndirectCommandBuffer>)source
                      sourceRange:(NSRange)sourceRange
                      destination:(id<MTLIndirectCommandBuffer>)destination
                 destinationIndex:(NSUInteger)destinationIndex
{
    NVDMTLCommandBuffer *cb = nvdEncoderCommandBuffer(self);
    if (![source isKindOfClass:[NVDMTLIndirectCommandBuffer class]] ||
        ![destination isKindOfClass:[NVDMTLIndirectCommandBuffer class]] ||
        source.device != self.device || destination.device != self.device) {
        [cb rejectEncoding];
        return;
    }
    NVDMTLIndirectCommandBuffer *srcICB = (NVDMTLIndirectCommandBuffer *)source;
    NVDMTLIndirectCommandBuffer *dstICB = (NVDMTLIndirectCommandBuffer *)destination;
    if (sourceRange.location > srcICB.size || sourceRange.length > srcICB.size - sourceRange.location ||
        destinationIndex > dstICB.size || sourceRange.length > dstICB.size - destinationIndex) {
        [cb rejectEncoding];
        return;
    }
    [cb retainResourceIfNeeded:srcICB];
    [cb retainResourceIfNeeded:dstICB];
    if (cb) {
        [cb appendTransfer:^BOOL {
            return [srcICB copyRange:sourceRange toICB:dstICB destinationIndex:destinationIndex];
        }];
    } else {
        [srcICB copyRange:sourceRange toICB:dstICB destinationIndex:destinationIndex];
    }
}

- (void)optimizeIndirectCommandBuffer:(id<MTLIndirectCommandBuffer>)indirectCommandBuffer
                            withRange:(NSRange)range
{
    NVDMTLCommandBuffer *cb = nvdEncoderCommandBuffer(self);
    if (![indirectCommandBuffer isKindOfClass:[NVDMTLIndirectCommandBuffer class]] ||
        indirectCommandBuffer.device != self.device ||
        range.location > indirectCommandBuffer.size ||
        range.length > indirectCommandBuffer.size - range.location) {
        [cb rejectEncoding];
        return;
    }
    [cb retainResourceIfNeeded:indirectCommandBuffer];
    /* CPU-side slot representation is already compact; optimization is a validated no-op. */
}

@end

#pragma clang diagnostic pop
