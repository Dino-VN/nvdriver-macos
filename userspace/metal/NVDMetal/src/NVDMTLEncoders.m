/* SPDX-License-Identifier: MIT
 *
 * Compute, blit and render command encoders.
 * All subclass _MTLCommandEncoder directly (same pattern as AppleParavirtGPUMetal).
 */

#import "NVDMTLPrivate.h"

#include <string.h>

static BOOL validBindingRange(NSRange range, NSUInteger capacity)
{
    return range.location <= capacity && range.length <= capacity - range.location;
}

// Keep weak references until a draw/dispatch snapshots the current bindings.
// The masks distinguish explicit nil unbinds from expired unretained resources.
typedef struct {
    __weak NVDMTLTexture *textures[NVD_MAX_TEXTURE_BINDINGS];
    __weak NVDMTLSamplerState *samplers[NVD_MAX_SAMPLER_BINDINGS];
    uint32_t textureMask, samplerMask;
} NVDSampleState;

static void bindSampleTexture(NVDSampleState *state, NVDMTLCommandBuffer *command,
                              id<MTLTexture> texture, NSUInteger index)
{
    if (index >= NVD_MAX_TEXTURE_BINDINGS || (texture &&
        (![texture isKindOfClass:NVDMTLTexture.class] || texture.device != command.device ||
         (texture.usage && !(texture.usage & MTLTextureUsageShaderRead))))) {
        [command rejectEncoding];
        return;
    }
    state->textures[index] = (NVDMTLTexture *)texture;
    if (texture) state->textureMask |= 1U << index;
    else state->textureMask &= ~(1U << index);
    [command retainResourceIfNeeded:texture];
}

static void bindSamplerState(NVDSampleState *state, NVDMTLCommandBuffer *command,
                              id<MTLSamplerState> sampler, NSUInteger index)
{
    if (index >= NVD_MAX_SAMPLER_BINDINGS || (sampler &&
        (![sampler isKindOfClass:NVDMTLSamplerState.class] || sampler.device != command.device))) {
        [command rejectEncoding];
        return;
    }
    state->samplers[index] = (NVDMTLSamplerState *)sampler;
    if (sampler) state->samplerMask |= 1U << index;
    else state->samplerMask &= ~(1U << index);
    [command retainResourceIfNeeded:sampler];
}

static BOOL snapshotSamples(NVDSampleState *state, NVDMTLCommandBuffer *command,
                            nvd_sample_bindings_t *out)
{
    out->texture_mask = state->textureMask;
    out->sampler_mask = state->samplerMask;
    for (uint32_t mask = state->textureMask; mask; mask &= mask - 1) {
        unsigned i = __builtin_ctz(mask);
        NVDMTLTexture *t = state->textures[i];
        if (!t) return NO;
        // The CPU-only mock accepts opaque textures for its stub kernels.
        if (!t.linearBuffer && !command.nvdQueue.nvdDevice.backend->ops->linear_color_sampling)
            continue;
        if (!t.linearBuffer || (t.iosurface && ![command useIOSurfaceSampleTexture:t]))
            return NO;
        out->textures[i] = (nvd_texture_binding_t){
            .buffer = t.linearBuffer.backendBuffer, .offset = t.bufferOffset,
            .width = (uint32_t)t.width, .height = (uint32_t)t.height,
            .row_pitch = (uint32_t)t.linearRowPitch, .bgra = t.pixelFormat == MTLPixelFormatBGRA8Unorm,
        };
    }
    for (uint32_t mask = state->samplerMask; mask; mask &= mask - 1) {
        unsigned i = __builtin_ctz(mask);
        NVDMTLSamplerState *sampler = state->samplers[i];
        if (!sampler) return NO;
        out->samplers[i] = sampler.sampler;
    }
    return YES;
}

#pragma mark - NVDMTLComputeCommandEncoder

@implementation NVDMTLComputeCommandEncoder {
    NVDMTLCommandBuffer *_cmdBuf;
    NVDMTLComputePipelineState *_pipeline;
    nvd_buffer_binding_t _buffers[NVD_MAX_BUFFER_BINDINGS];
    NVDSampleState _samples;
    uint32_t _tgMemLengths[NVD_MAX_THREADGROUP_MEM_BINDINGS];
    BOOL _ended;
}

- (nullable instancetype)initWithNVDCommandBuffer:(NVDMTLCommandBuffer *)commandBuffer
{
    if (!commandBuffer)
        return nil;
    self = [super initWithCommandBuffer:commandBuffer];
    if (!self)
        return nil;
    _cmdBuf = commandBuffer;
    memset(_buffers, 0, sizeof(_buffers));
    memset(_tgMemLengths, 0, sizeof(_tgMemLengths));
    return self;
}

- (id<MTLDevice>)device
{
    return _cmdBuf.device;
}

- (MTLDispatchType)dispatchType
{
    return MTLDispatchTypeSerial;
}

- (void)setComputePipelineState:(id<MTLComputePipelineState>)state
{
    if ([state isKindOfClass:[NVDMTLComputePipelineState class]]) {
        _pipeline = (NVDMTLComputePipelineState *)state;
        [_cmdBuf retainResourceIfNeeded:_pipeline];
    }
}

- (void)setBuffer:(nullable id<MTLBuffer>)buffer offset:(NSUInteger)offset atIndex:(NSUInteger)index
{
    if (index >= NVD_MAX_BUFFER_BINDINGS)
        return;
    if ([buffer isKindOfClass:[NVDMTLBuffer class]]) {
        NVDMTLBuffer *nvdBuf = (NVDMTLBuffer *)buffer;
        _buffers[index].buffer = nvdBuf.backendBuffer;
        _buffers[index].offset = offset;
        _buffers[index].bound = YES;
        [_cmdBuf retainResourceIfNeeded:nvdBuf];
    } else {
        _buffers[index].buffer = NULL;
        _buffers[index].offset = 0;
        _buffers[index].bound = NO;
    }
}

- (void)setBufferOffset:(NSUInteger)offset atIndex:(NSUInteger)index
{
    if (index < NVD_MAX_BUFFER_BINDINGS && _buffers[index].bound) {
        _buffers[index].offset = offset;
    }
}

- (void)setBuffers:(const id<MTLBuffer> __unsafe_unretained _Nullable * _Nonnull)buffers
           offsets:(const NSUInteger *)offsets
         withRange:(NSRange)range
{
    for (NSUInteger i = 0; i < range.length; i++) {
        [self setBuffer:buffers[i] offset:offsets[i] atIndex:(range.location + i)];
    }
}

- (void)setBytes:(const void *)bytes length:(NSUInteger)length atIndex:(NSUInteger)index
{
    if (_ended || index >= NVD_MAX_BUFFER_BINDINGS) return;
    id<MTLBuffer> tmp = [_cmdBuf copyInlineBytes:bytes length:length];
    [self setBuffer:tmp offset:0 atIndex:index];
}

- (void)setTexture:(nullable id<MTLTexture>)texture atIndex:(NSUInteger)index
{
    if (!_ended) bindSampleTexture(&_samples, _cmdBuf, texture, index);
}

- (void)setTextures:(const id<MTLTexture> __unsafe_unretained *)textures withRange:(NSRange)range
{
    if (_ended) return;
    if (!textures || !validBindingRange(range, NVD_MAX_TEXTURE_BINDINGS)) {
        [_cmdBuf rejectEncoding]; return;
    }
    for (NSUInteger i = 0; i < range.length; i++)
        [self setTexture:textures[i] atIndex:range.location + i];
}

- (void)setSamplerState:(nullable id<MTLSamplerState>)sampler atIndex:(NSUInteger)index
{
    if (!_ended) bindSamplerState(&_samples, _cmdBuf, sampler, index);
}

- (void)setSamplerStates:(const id<MTLSamplerState> __unsafe_unretained *)samplers withRange:(NSRange)range
{
    if (_ended) return;
    if (!samplers || !validBindingRange(range, NVD_MAX_SAMPLER_BINDINGS)) {
        [_cmdBuf rejectEncoding]; return;
    }
    for (NSUInteger i = 0; i < range.length; i++)
        [self setSamplerState:samplers[i] atIndex:range.location + i];
}

- (void)setThreadgroupMemoryLength:(NSUInteger)length atIndex:(NSUInteger)index
{
    if (index < NVD_MAX_THREADGROUP_MEM_BINDINGS) {
        _tgMemLengths[index] = (uint32_t)length;
    }
}

- (void)encodeDispatchWithGrid:(MTLSize)grid
                   threadgroup:(MTLSize)tg
               dispatchThreads:(BOOL)dispatchThreads
{
    if (_ended)
        return;
    nvd_cmd_t cmd;
    memset(&cmd, 0, sizeof(cmd));
    cmd.type = NVD_CMD_COMPUTE_DISPATCH;
    cmd.u.compute.shader = _pipeline ? _pipeline.backendShader : NULL;
    cmd.u.compute.grid_size[0] = (uint32_t)grid.width;
    cmd.u.compute.grid_size[1] = (uint32_t)grid.height;
    cmd.u.compute.grid_size[2] = (uint32_t)grid.depth;
    cmd.u.compute.threadgroup_size[0] = (uint32_t)tg.width;
    cmd.u.compute.threadgroup_size[1] = (uint32_t)tg.height;
    cmd.u.compute.threadgroup_size[2] = (uint32_t)tg.depth;
    cmd.u.compute.dispatch_threads = dispatchThreads ? true : false;
    memcpy(cmd.u.compute.buffers, _buffers, sizeof(_buffers));
    if (!snapshotSamples(&_samples, _cmdBuf, &cmd.u.compute.samples)) {
        [_cmdBuf rejectEncoding]; return;
    }
    memcpy(cmd.u.compute.threadgroup_mem_lengths, _tgMemLengths, sizeof(_tgMemLengths));
    [_cmdBuf appendCommand:&cmd];
}

- (void)dispatchThreadgroups:(MTLSize)threadgroupsPerGrid
       threadsPerThreadgroup:(MTLSize)threadsPerThreadgroup
{
    [self encodeDispatchWithGrid:threadgroupsPerGrid
                     threadgroup:threadsPerThreadgroup
                 dispatchThreads:NO];
}

- (void)dispatchThreads:(MTLSize)threadsPerGrid
  threadsPerThreadgroup:(MTLSize)threadsPerThreadgroup
{
    [self encodeDispatchWithGrid:threadsPerGrid
                     threadgroup:threadsPerThreadgroup
                 dispatchThreads:YES];
}

- (void)memoryBarrierWithScope:(MTLBarrierScope)scope
{
    if (_ended)
        return;
    nvd_cmd_t cmd;
    memset(&cmd, 0, sizeof(cmd));
    cmd.type = NVD_CMD_MEMORY_BARRIER;
    cmd.u.barrier.scope = (uint64_t)scope;
    [_cmdBuf appendCommand:&cmd];
}

- (void)memoryBarrierWithResources:(const id<MTLResource> __nonnull [__nonnull])resources
                             count:(NSUInteger)count
{
    (void)resources;
    (void)count;
    [self memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
}

- (void)endEncoding
{
    if (_ended)
        return;
    _ended = YES;
    [super endEncoding];
}

@end

#pragma mark - NVDMTLBlitCommandEncoder

@implementation NVDMTLBlitCommandEncoder {
    NVDMTLCommandBuffer *_cmdBuf;
    BOOL _ended;
}

- (nullable instancetype)initWithNVDCommandBuffer:(NVDMTLCommandBuffer *)commandBuffer
{
    if (!commandBuffer)
        return nil;
    self = [super initWithCommandBuffer:commandBuffer];
    if (!self)
        return nil;
    _cmdBuf = commandBuffer;
    return self;
}

- (id<MTLDevice>)device
{
    return _cmdBuf.device;
}

- (void)copyFromBuffer:(id<MTLBuffer>)sourceBuffer
          sourceOffset:(NSUInteger)sourceOffset
              toBuffer:(id<MTLBuffer>)destinationBuffer
     destinationOffset:(NSUInteger)destinationOffset
                  size:(NSUInteger)size
{
    if (_ended)
        return;
    if (![sourceBuffer isKindOfClass:[NVDMTLBuffer class]] ||
        ![destinationBuffer isKindOfClass:[NVDMTLBuffer class]]) {
        return;
    }

    NVDMTLBuffer *src = (NVDMTLBuffer *)sourceBuffer;
    NVDMTLBuffer *dst = (NVDMTLBuffer *)destinationBuffer;
    [_cmdBuf retainResourceIfNeeded:src];
    [_cmdBuf retainResourceIfNeeded:dst];

    nvd_cmd_t cmd;
    memset(&cmd, 0, sizeof(cmd));
    cmd.type = NVD_CMD_BLIT_COPY_BUFFER;
    cmd.u.blit_copy.src = src.backendBuffer;
    cmd.u.blit_copy.src_offset = sourceOffset;
    cmd.u.blit_copy.dst = dst.backendBuffer;
    cmd.u.blit_copy.dst_offset = destinationOffset;
    cmd.u.blit_copy.size = size;
    [_cmdBuf appendCommand:&cmd];
}

- (void)fillBuffer:(id<MTLBuffer>)buffer range:(NSRange)range value:(uint8_t)value
{
    if (_ended || ![buffer isKindOfClass:[NVDMTLBuffer class]])
        return;
    NVDMTLBuffer *dst = (NVDMTLBuffer *)buffer;
    [_cmdBuf retainResourceIfNeeded:dst];

    nvd_cmd_t cmd;
    memset(&cmd, 0, sizeof(cmd));
    cmd.type = NVD_CMD_BLIT_FILL_BUFFER;
    cmd.u.blit_fill.dst = dst.backendBuffer;
    cmd.u.blit_fill.offset = range.location;
    cmd.u.blit_fill.size = range.length;
    cmd.u.blit_fill.value = value;
    [_cmdBuf appendCommand:&cmd];
}

- (void)synchronizeResource:(id<MTLResource>)resource
{
    (void)resource;
    /* No-op in mock backend; real backend will flush host/VRAM staging. */
}

- (void)endEncoding
{
    if (_ended)
        return;
    _ended = YES;
    [super endEncoding];
}

@end

/* Graphics subset with one linear color attachment. */
// Preserve Mac2 vertex state separately from the AIR sampling slots.
enum { VertexTextures = 128 };

@implementation NVDMTLRenderCommandEncoder {
    NVDMTLCommandBuffer *_renderCommand;
    BOOL _ended, _invalid;
    NVDMTLTexture *_renderTarget;
    NVDMTLRenderPipelineState *_renderPipeline;
    nvd_buffer_binding_t _vertexBindings[NVD_MAX_BUFFER_BINDINGS];
    nvd_buffer_binding_t _fragmentBindings[NVD_MAX_BUFFER_BINDINGS];
    __weak NVDMTLTexture *_vertexTextures[VertexTextures];
    __weak NVDMTLSamplerState *_vertexSamplers[NVD_MAX_SAMPLER_BINDINGS];
    NVDSampleState _samples;
    nvd_render_state_t _state;
    MTLVisibilityResultMode _visibilityMode;
    NSUInteger _visibilityBufferLength;
}

- (nullable instancetype)initWithNVDCommandBuffer:(NVDMTLCommandBuffer *)commandBuffer
                                      descriptor:(MTLRenderPassDescriptor *)d
{
    if (!commandBuffer || !d) return nil;
    self = [super initWithCommandBuffer:commandBuffer];
    if (!self) return nil;
    MTLRenderPassColorAttachmentDescriptor *a = d.colorAttachments[0];
    if (![a.texture isKindOfClass:[NVDMTLTexture class]]) { [super endEncoding]; return nil; }
    NVDMTLTexture *texture = (NVDMTLTexture *)a.texture;
    if (!texture.linearBuffer || texture.device != commandBuffer.device || a.level || a.slice || a.depthPlane ||
        a.resolveTexture || d.depthAttachment.texture || d.stencilAttachment.texture ||
        (a.loadAction != MTLLoadActionClear && a.loadAction != MTLLoadActionLoad &&
         a.loadAction != MTLLoadActionDontCare) ||
        (a.storeAction != MTLStoreActionStore && a.storeAction != MTLStoreActionDontCare))
        { [super endEncoding]; return nil; }
    for (unsigned i = 1; i < 8; i++) if (d.colorAttachments[i].texture) { [super endEncoding]; return nil; }
    // CAMetalLayer on 25G342 uses the default usage for BGRA8 IOSurface drawables.
    if (texture.usage != MTLTextureUsageUnknown && !(texture.usage & MTLTextureUsageRenderTarget)) {
        [super endEncoding];
        return nil;
    }
    if (texture.iosurface && ![commandBuffer useIOSurfaceRenderTarget:texture loadAction:a.loadAction
                                                        storeAction:a.storeAction]) {
        [super endEncoding];
        return nil;
    }
    _renderCommand = commandBuffer;
    _renderTarget = texture;
    _state.viewport_count = 1;
    _state.viewports[0] = (nvd_viewport_t){0, 0, texture.width, texture.height, 0, 1};
    if (d.visibilityResultBuffer.device == commandBuffer.device)
        _visibilityBufferLength = d.visibilityResultBuffer.length;
    [commandBuffer retainResourceIfNeeded:texture];
    if (a.loadAction != MTLLoadActionClear)
        return self;
    nvd_cmd_t cmd = { .type = NVD_CMD_CLEAR_COLOR };
    cmd.u.clear_color.buffer = texture.linearBuffer.backendBuffer;
    cmd.u.clear_color.offset = texture.bufferOffset;
    cmd.u.clear_color.width = (uint32_t)texture.width;
    cmd.u.clear_color.height = (uint32_t)texture.height;
    cmd.u.clear_color.row_pitch = (uint32_t)texture.linearRowPitch;
    cmd.u.clear_color.bgra = texture.pixelFormat == MTLPixelFormatBGRA8Unorm;
    cmd.u.clear_color.color[0] = a.clearColor.red;
    cmd.u.clear_color.color[1] = a.clearColor.green;
    cmd.u.clear_color.color[2] = a.clearColor.blue;
    cmd.u.clear_color.color[3] = a.clearColor.alpha;
    [commandBuffer appendCommand:&cmd];
    return self;
}

- (void)rejectDraw
{
    if (_invalid || _ended) return;
    _invalid = YES;
    [_renderCommand rejectEncoding];
}
- (void)setRenderPipelineState:(id<MTLRenderPipelineState>)state {
    if (_ended) return;
    if (![state isKindOfClass:[NVDMTLRenderPipelineState class]] || state.device != _renderCommand.device ||
        [(NVDMTLRenderPipelineState *)state pixelFormat] != _renderTarget.pixelFormat) {
        [self rejectDraw]; return;
    }
    _renderPipeline = (NVDMTLRenderPipelineState *)state;
}
- (void)bindBuffer:(id<MTLBuffer>)buffer offset:(NSUInteger)offset index:(NSUInteger)index fragment:(BOOL)fragment {
    if (_ended) return;
    if (index >= NVD_MAX_BUFFER_BINDINGS || (buffer && (![buffer isKindOfClass:[NVDMTLBuffer class]] ||
        buffer.device != _renderCommand.device || offset >= buffer.length))) { [self rejectDraw]; return; }
    nvd_buffer_binding_t *bindings = fragment ? _fragmentBindings : _vertexBindings;
    bindings[index] = (nvd_buffer_binding_t){ .buffer = [(NVDMTLBuffer *)buffer backendBuffer], .offset = offset, .bound = buffer != nil };
    [_renderCommand retainResourceIfNeeded:buffer];
}
- (void)setViewport:(MTLViewport)vp
{
    [self setViewports:&vp count:1];
}

- (void)setViewports:(const MTLViewport *)viewports count:(NSUInteger)count
{
    if (_ended || _invalid) return;
    if (!count || count > NVD_MAX_VIEWPORTS || !viewports) { [self rejectDraw]; return; }
    for (NSUInteger i = 0; i < count; i++) {
        MTLViewport vp = viewports[i];
        if (!isfinite(vp.originX) || !isfinite(vp.originY) || !isfinite(vp.width) ||
            !isfinite(vp.height) || vp.width <= 0 || vp.height <= 0 ||
            !(vp.znear >= 0 && vp.znear <= 1 && vp.zfar >= 0 && vp.zfar <= 1)) {
            [self rejectDraw]; return;
        }
        _state.viewports[i] = (nvd_viewport_t){vp.originX, vp.originY, vp.width, vp.height, vp.znear, vp.zfar};
    }
    _state.viewport_count = (unsigned)count;
}

- (void)setScissorRect:(MTLScissorRect)rect
{
    [self setScissorRects:&rect count:1];
}

- (void)setScissorRects:(const MTLScissorRect *)rects count:(NSUInteger)count
{
    if (_ended || _invalid) return;
    if (!count || count > NVD_MAX_VIEWPORTS || !rects) { [self rejectDraw]; return; }
    for (NSUInteger i = 0; i < count; i++) {
        MTLScissorRect r = rects[i];
        if (r.x > _renderTarget.width || r.y > _renderTarget.height ||
            r.width > _renderTarget.width - r.x || r.height > _renderTarget.height - r.y) {
            [self rejectDraw]; return;
        }
        _state.scissors[i] = (nvd_scissor_rect_t){(uint32_t)r.x, (uint32_t)r.y,
            (uint32_t)r.width, (uint32_t)r.height};
    }
    _state.scissor_count = (unsigned)count;
}

- (void)setFrontFacingWinding:(MTLWinding)winding
{
    if (_ended) return;
    if (winding > MTLWindingCounterClockwise) { [self rejectDraw]; return; }
    _state.front_ccw = winding == MTLWindingCounterClockwise;
}

- (void)setCullMode:(MTLCullMode)mode
{
    if (_ended) return;
    if (mode > MTLCullModeBack) { [self rejectDraw]; return; }
    _state.cull_front = mode == MTLCullModeFront;
    _state.cull_back = mode == MTLCullModeBack;
}

- (void)setDepthClipMode:(MTLDepthClipMode)mode
{
    if (_ended) return;
    if (mode > MTLDepthClipModeClamp) { [self rejectDraw]; return; }
    _state.depth_clamp = mode == MTLDepthClipModeClamp;
}

- (void)setTriangleFillMode:(MTLTriangleFillMode)mode
{
    if (_ended) return;
    if (mode > MTLTriangleFillModeLines) { [self rejectDraw]; return; }
    _state.wireframe = mode == MTLTriangleFillModeLines;
}

- (void)setDepthBias:(float)bias slopeScale:(float)slope clamp:(float)clamp
{
    if (_ended) return;
    if (!isfinite(bias) || !isfinite(slope) || !isfinite(clamp)) { [self rejectDraw]; return; }
    _state.depth_bias = bias;
    _state.slope_scale = slope;
    _state.bias_clamp = clamp;
}

- (void)setBlendColorRed:(float)red green:(float)green blue:(float)blue alpha:(float)alpha
{
    if (_ended) return;
    _state.blend_color[0] = red;
    _state.blend_color[1] = green;
    _state.blend_color[2] = blue;
    _state.blend_color[3] = alpha;
}

- (void)setStencilReferenceValue:(uint32_t)value
{
    [self setStencilFrontReferenceValue:value backReferenceValue:value];
}

- (void)setStencilFrontReferenceValue:(uint32_t)front backReferenceValue:(uint32_t)back
{
    if (_ended) return;
    // clc597.h SET_[BACK_]STENCIL_FUNC_REF uses the low eight bits.
    _state.stencil_front = (uint8_t)front;
    _state.stencil_back = (uint8_t)back;
}

- (void)setVisibilityResultMode:(MTLVisibilityResultMode)mode offset:(NSUInteger)offset
{
    if (_ended) return;
    // MTLRenderCommandEncoder.h requires 8-byte aligned query slots.
    if (mode > MTLVisibilityResultModeCounting || (offset & 7) ||
        (mode != MTLVisibilityResultModeDisabled &&
         (offset > _visibilityBufferLength || _visibilityBufferLength - offset < 8))) {
        [self rejectDraw]; return;
    }
    _visibilityMode = mode;
}

- (void)setDepthStencilState:(nullable id<MTLDepthStencilState>)state
{
    if (_ended) return;
    if (state && (![state isKindOfClass:[NVDMTLDepthStencilState class]] ||
                  state.device != _renderCommand.device)) {
        [self rejectDraw];
        return;
    }
    // Every NVDMTLDepthStencilState has disabled depth/stencil. The C597
    // initialization in nvd_pushbuf.c already disables both hardware tests.
    [_renderCommand retainResourceIfNeeded:state];
}

- (void)bindBytes:(const void *)bytes length:(NSUInteger)length index:(NSUInteger)index fragment:(BOOL)fragment
{
    if (_ended || _invalid) return;
    if (index >= NVD_MAX_BUFFER_BINDINGS) { [self rejectDraw]; return; }
    id<MTLBuffer> tmp = [_renderCommand copyInlineBytes:bytes length:length];
    if (!tmp) { [self rejectDraw]; return; }
    [self bindBuffer:tmp offset:0 index:index fragment:fragment];
}
- (void)setVertexBytes:(const void *)bytes length:(NSUInteger)length atIndex:(NSUInteger)index
{ [self bindBytes:bytes length:length index:index fragment:NO]; }
- (void)setFragmentBytes:(const void *)bytes length:(NSUInteger)length atIndex:(NSUInteger)index
{ [self bindBytes:bytes length:length index:index fragment:YES]; }

- (void)bindBuffers:(const id<MTLBuffer> __unsafe_unretained *)buffers offsets:(const NSUInteger *)offsets
              range:(NSRange)range fragment:(BOOL)fragment
{
    if (_ended || _invalid) return;
    if (!buffers || !offsets || !validBindingRange(range, NVD_MAX_BUFFER_BINDINGS)) { [self rejectDraw]; return; }
    for (NSUInteger i = 0; i < range.length; i++)
        [self bindBuffer:buffers[i] offset:offsets[i] index:range.location + i fragment:fragment];
}
- (void)setVertexBuffers:(const id<MTLBuffer> __unsafe_unretained *)buffers
                 offsets:(const NSUInteger *)offsets withRange:(NSRange)range
{ [self bindBuffers:buffers offsets:offsets range:range fragment:NO]; }
- (void)setFragmentBuffers:(const id<MTLBuffer> __unsafe_unretained *)buffers
                   offsets:(const NSUInteger *)offsets withRange:(NSRange)range
{ [self bindBuffers:buffers offsets:offsets range:range fragment:YES]; }
- (void)setVertexBufferOffset:(NSUInteger)offset atIndex:(NSUInteger)index
{
    if (index >= NVD_MAX_BUFFER_BINDINGS || !_vertexBindings[index].bound) { [self rejectDraw]; return; }
    if (!_ended) _vertexBindings[index].offset = offset;
}
- (void)setFragmentBufferOffset:(NSUInteger)offset atIndex:(NSUInteger)index
{
    if (index >= NVD_MAX_BUFFER_BINDINGS || !_fragmentBindings[index].bound) { [self rejectDraw]; return; }
    if (!_ended) _fragmentBindings[index].offset = offset;
}

- (void)setVertexBuffer:(id<MTLBuffer>)buffer offset:(NSUInteger)offset atIndex:(NSUInteger)index
{ [self bindBuffer:buffer offset:offset index:index fragment:NO]; }
- (void)setFragmentBuffer:(id<MTLBuffer>)buffer offset:(NSUInteger)offset atIndex:(NSUInteger)index
{ [self bindBuffer:buffer offset:offset index:index fragment:YES]; }
- (void)bindTexture:(id<MTLTexture>)texture index:(NSUInteger)index fragment:(BOOL)fragment
{
    if (_ended || _invalid) return;
    if (fragment) {
        bindSampleTexture(&_samples, _renderCommand, texture, index);
        return;
    }
    if (index >= VertexTextures || (texture && (![texture isKindOfClass:NVDMTLTexture.class] ||
        texture.device != _renderCommand.device))) { [self rejectDraw]; return; }
    _vertexTextures[index] = (NVDMTLTexture *)texture;
    [_renderCommand retainResourceIfNeeded:texture];
}

- (void)bindSampler:(id<MTLSamplerState>)sampler index:(NSUInteger)index fragment:(BOOL)fragment
{
    if (_ended || _invalid) return;
    if (fragment) {
        bindSamplerState(&_samples, _renderCommand, sampler, index);
        return;
    }
    if (index >= NVD_MAX_SAMPLER_BINDINGS || (sampler && (![sampler isKindOfClass:[NVDMTLSamplerState class]] ||
        sampler.device != _renderCommand.device))) { [self rejectDraw]; return; }
    _vertexSamplers[index] = (NVDMTLSamplerState *)sampler;
    [_renderCommand retainResourceIfNeeded:sampler];
}

- (void)bindTextures:(const id<MTLTexture> __unsafe_unretained *)textures range:(NSRange)range fragment:(BOOL)fragment
{
    if (_ended || _invalid) return;
    if (!textures || !validBindingRange(range, fragment ? NVD_MAX_TEXTURE_BINDINGS : VertexTextures)) {
        [self rejectDraw]; return;
    }
    for (NSUInteger i = 0; i < range.length; i++)
        [self bindTexture:textures[i] index:range.location + i fragment:fragment];
}

- (void)bindSamplers:(const id<MTLSamplerState> __unsafe_unretained *)samplers range:(NSRange)range fragment:(BOOL)fragment
{
    if (_ended || _invalid) return;
    if (!samplers || !validBindingRange(range, NVD_MAX_SAMPLER_BINDINGS)) { [self rejectDraw]; return; }
    for (NSUInteger i = 0; i < range.length; i++)
        [self bindSampler:samplers[i] index:range.location + i fragment:fragment];
}

- (void)setVertexTexture:(nullable id<MTLTexture>)texture atIndex:(NSUInteger)index
{ [self bindTexture:texture index:index fragment:NO]; }
- (void)setFragmentTexture:(nullable id<MTLTexture>)texture atIndex:(NSUInteger)index
{ [self bindTexture:texture index:index fragment:YES]; }
- (void)setVertexTextures:(const id<MTLTexture> __unsafe_unretained *)textures withRange:(NSRange)range
{ [self bindTextures:textures range:range fragment:NO]; }
- (void)setFragmentTextures:(const id<MTLTexture> __unsafe_unretained *)textures withRange:(NSRange)range
{ [self bindTextures:textures range:range fragment:YES]; }
- (void)setVertexSamplerState:(nullable id<MTLSamplerState>)sampler atIndex:(NSUInteger)index
{ [self bindSampler:sampler index:index fragment:NO]; }
- (void)setFragmentSamplerState:(nullable id<MTLSamplerState>)sampler atIndex:(NSUInteger)index
{ [self bindSampler:sampler index:index fragment:YES]; }
- (void)setVertexSamplerStates:(const id<MTLSamplerState> __unsafe_unretained *)samplers withRange:(NSRange)range
{ [self bindSamplers:samplers range:range fragment:NO]; }
- (void)setFragmentSamplerStates:(const id<MTLSamplerState> __unsafe_unretained *)samplers withRange:(NSRange)range
{ [self bindSamplers:samplers range:range fragment:YES]; }

// RM allocations stay mapped for their lifetime. These declarations require
// no extra residency operation. MTLRenderCommandEncoder.h explicitly leaves
// the lifetime of indirectly referenced resources with the caller.
- (void)useResource:(id<MTLResource>)resource usage:(MTLResourceUsage)usage stages:(MTLRenderStages)stages
{
    if (_ended) return;
    if (!usage || !stages || resource.device != _renderCommand.device) [self rejectDraw];
}

- (void)useResource:(id<MTLResource>)resource usage:(MTLResourceUsage)usage
{ [self useResource:resource usage:usage stages:MTLRenderStageVertex | MTLRenderStageFragment]; }

- (void)useResources:(const id<MTLResource> __unsafe_unretained *)resources count:(NSUInteger)count
               usage:(MTLResourceUsage)usage stages:(MTLRenderStages)stages
{
    if (_ended || _invalid) return;
    if (count && !resources) { [self rejectDraw]; return; }
    for (NSUInteger i = 0; i < count && !_invalid; i++)
        [self useResource:resources[i] usage:usage stages:stages];
}

- (void)useResources:(const id<MTLResource> __unsafe_unretained *)resources count:(NSUInteger)count
               usage:(MTLResourceUsage)usage
{ [self useResources:resources count:count usage:usage stages:MTLRenderStageVertex | MTLRenderStageFragment]; }

- (void)useHeap:(id<MTLHeap>)heap stages:(MTLRenderStages)stages
{
    if (_ended) return;
    if (!stages || heap.device != _renderCommand.device) { [self rejectDraw]; return; }
    [_renderCommand retainResourceIfNeeded:heap];
}

- (void)useHeap:(id<MTLHeap>)heap
{ [self useHeap:heap stages:MTLRenderStageVertex | MTLRenderStageFragment]; }

- (void)useHeaps:(const id<MTLHeap> __unsafe_unretained *)heaps count:(NSUInteger)count stages:(MTLRenderStages)stages
{
    if (_ended || _invalid) return;
    if (count && !heaps) { [self rejectDraw]; return; }
    for (NSUInteger i = 0; i < count && !_invalid; i++)
        [self useHeap:heaps[i] stages:stages];
}

- (void)useHeaps:(const id<MTLHeap> __unsafe_unretained *)heaps count:(NSUInteger)count
{ [self useHeaps:heaps count:count stages:MTLRenderStageVertex | MTLRenderStageFragment]; }

- (void)memoryBarrierWithScope:(MTLBarrierScope)scope afterStages:(MTLRenderStages)after
                  beforeStages:(MTLRenderStages)before
{
    if (_ended || _invalid || !scope || !after || !before) return;
    nvd_cmd_t cmd = {.type = NVD_CMD_MEMORY_BARRIER};
    cmd.u.barrier = (nvd_cmd_memory_barrier_t){.scope = scope, .render = true};
    [_renderCommand appendCommand:&cmd];
}

- (void)memoryBarrierWithResources:(const id<MTLResource> __unsafe_unretained *)resources count:(NSUInteger)count
                       afterStages:(MTLRenderStages)after beforeStages:(MTLRenderStages)before
{
    if (!count) return;
    [self useResources:resources count:count usage:MTLResourceUsageRead | MTLResourceUsageWrite stages:after | before];
    [self memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures | MTLBarrierScopeRenderTargets
                     afterStages:after beforeStages:before];
}

- (void)encodeTriangles:(MTLPrimitiveType)type first:(NSUInteger)start count:(NSUInteger)count
             instances:(NSUInteger)instances baseVertex:(NSInteger)baseVertex baseInstance:(NSUInteger)baseInstance
           indexBuffer:(id<MTLBuffer>)indices offset:(NSUInteger)offset indexBytes:(NSUInteger)indexBytes
{
    if (_ended || _invalid) return;
    // No C597 occlusion reports yet. Never complete a draw with stale results.
    if (_visibilityMode != MTLVisibilityResultModeDisabled || !_renderPipeline || (type != MTLPrimitiveTypeTriangle && type != MTLPrimitiveTypeTriangleStrip) ||
        count > UINT32_MAX || start > UINT32_MAX - count || !instances || instances > UINT32_MAX ||
        baseInstance > UINT32_MAX - (instances - 1) || baseVertex < INT32_MIN || baseVertex > INT32_MAX ||
        (indexBytes && (![indices isKindOfClass:[NVDMTLBuffer class]] || indices.device != _renderCommand.device ||
            offset % indexBytes || offset > indices.length || count > (indices.length - offset) / indexBytes))) {
        [self rejectDraw]; return;
    }
    nvd_cmd_t cmd = {.type = NVD_CMD_DRAW_TRIANGLES};
    if (!snapshotSamples(&_samples, _renderCommand, &cmd.u.draw.samples)) {
        [self rejectDraw]; return;
    }
    cmd.u.draw.target = (nvd_cmd_clear_color_t){ .buffer = _renderTarget.linearBuffer.backendBuffer,
        .offset = _renderTarget.bufferOffset, .width = (uint32_t)_renderTarget.width,
        .height = (uint32_t)_renderTarget.height, .row_pitch = (uint32_t)_renderTarget.linearRowPitch,
        .bgra = _renderTarget.pixelFormat == MTLPixelFormatBGRA8Unorm };
    cmd.u.draw.triangle_strip = type == MTLPrimitiveTypeTriangleStrip;
    cmd.u.draw.state = _state;
    cmd.u.draw.vertex = _renderPipeline.vertexShader;
    cmd.u.draw.fragment = _renderPipeline.fragmentShader;
    memcpy(cmd.u.draw.vertex_buffers, _vertexBindings, sizeof(_vertexBindings));
    memcpy(cmd.u.draw.fragment_buffers, _fragmentBindings, sizeof(_fragmentBindings));
    cmd.u.draw.layout = _renderPipeline.vertexLayout;
    cmd.u.draw.params = (nvd_draw_params_t){
        .first = (uint32_t)start, .count = (uint32_t)count, .instances = (uint32_t)instances,
        .base_vertex = (int32_t)baseVertex, .base_instance = (uint32_t)baseInstance, .index_bytes = (uint32_t)indexBytes,
    };
    if (indexBytes) {
        cmd.u.draw.indices = (nvd_buffer_binding_t){ .buffer = [(NVDMTLBuffer *)indices backendBuffer],
            .offset = offset, .bound = true };
        [_renderCommand retainResourceIfNeeded:indices];
    }
    cmd.u.draw.premultiplied_alpha = _renderPipeline.premultipliedAlpha;
    [_renderCommand retainResourceIfNeeded:_renderPipeline];
    [_renderCommand appendCommand:&cmd];
}
- (void)drawPrimitives:(MTLPrimitiveType)type vertexStart:(NSUInteger)start vertexCount:(NSUInteger)count
{ [self drawPrimitives:type vertexStart:start vertexCount:count instanceCount:1]; }
- (void)drawPrimitives:(MTLPrimitiveType)type vertexStart:(NSUInteger)start vertexCount:(NSUInteger)count instanceCount:(NSUInteger)instances
{ [self drawPrimitives:type vertexStart:start vertexCount:count instanceCount:instances baseInstance:0]; }
- (void)drawPrimitives:(MTLPrimitiveType)type vertexStart:(NSUInteger)start vertexCount:(NSUInteger)count instanceCount:(NSUInteger)instances baseInstance:(NSUInteger)base
{
    [self encodeTriangles:type first:start count:count instances:instances baseVertex:0 baseInstance:base
              indexBuffer:nil offset:0 indexBytes:0];
}
- (void)drawIndexedPrimitives:(MTLPrimitiveType)type indexCount:(NSUInteger)count indexType:(MTLIndexType)indexType
                indexBuffer:(id<MTLBuffer>)indices indexBufferOffset:(NSUInteger)offset
{
    [self drawIndexedPrimitives:type indexCount:count indexType:indexType indexBuffer:indices
              indexBufferOffset:offset instanceCount:1];
}
- (void)drawIndexedPrimitives:(MTLPrimitiveType)type indexCount:(NSUInteger)count indexType:(MTLIndexType)indexType
                indexBuffer:(id<MTLBuffer>)indices indexBufferOffset:(NSUInteger)offset instanceCount:(NSUInteger)instances
{
    [self drawIndexedPrimitives:type indexCount:count indexType:indexType indexBuffer:indices
              indexBufferOffset:offset instanceCount:instances baseVertex:0 baseInstance:0];
}
- (void)drawIndexedPrimitives:(MTLPrimitiveType)type indexCount:(NSUInteger)count indexType:(MTLIndexType)indexType
                indexBuffer:(id<MTLBuffer>)indices indexBufferOffset:(NSUInteger)offset instanceCount:(NSUInteger)instances
                 baseVertex:(NSInteger)baseVertex baseInstance:(NSUInteger)baseInstance
{
    if (indexType != MTLIndexTypeUInt16 && indexType != MTLIndexTypeUInt32) { [self rejectDraw]; return; }
    [self encodeTriangles:type first:0 count:count instances:instances baseVertex:baseVertex baseInstance:baseInstance
              indexBuffer:indices offset:offset indexBytes:indexType == MTLIndexTypeUInt16 ? 2 : 4];
}
- (void)endEncoding {
    if (_ended) return;
    _ended = YES;
    [super endEncoding];
}
@end
