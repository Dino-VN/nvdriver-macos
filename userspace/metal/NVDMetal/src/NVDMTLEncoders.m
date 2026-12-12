/* SPDX-License-Identifier: MIT
 *
 * NVDMTLComputeCommandEncoder & NVDMTLBlitCommandEncoder.
 * Both subclass _MTLCommandEncoder directly (same pattern as AppleParavirtGPUMetal).
 */

#import "NVDMTLPrivate.h"

#include <string.h>

#pragma mark - NVDMTLComputeCommandEncoder

@implementation NVDMTLComputeCommandEncoder {
    NVDMTLCommandBuffer *_cmdBuf;
    NVDMTLComputePipelineState *_pipeline;
    nvd_buffer_binding_t _buffers[NVD_MAX_BUFFER_BINDINGS];
    nvd_texture_t *_textures[NVD_MAX_TEXTURE_BINDINGS];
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
    memset(_textures, 0, sizeof(_textures));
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
    if (index >= NVD_MAX_TEXTURE_BINDINGS)
        return;
    if ([texture isKindOfClass:[NVDMTLTexture class]]) {
        NVDMTLTexture *nvdTex = (NVDMTLTexture *)texture;
        _textures[index] = nvdTex.backendTexture;
        [_cmdBuf retainResourceIfNeeded:nvdTex];
    } else {
        _textures[index] = NULL;
    }
}

- (void)setTextures:(const id<MTLTexture> __unsafe_unretained _Nullable * _Nonnull)textures
          withRange:(NSRange)range
{
    for (NSUInteger i = 0; i < range.length; i++) {
        [self setTexture:textures[i] atIndex:(range.location + i)];
    }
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
    memcpy(cmd.u.compute.textures, _textures, sizeof(_textures));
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
@implementation NVDMTLRenderCommandEncoder {
    NVDMTLCommandBuffer *_renderCommand;
    BOOL _ended, _invalid;
    NVDMTLTexture *_renderTarget;
    NVDMTLRenderPipelineState *_renderPipeline;
    nvd_buffer_binding_t _vertexBindings[NVD_MAX_BUFFER_BINDINGS];
    nvd_buffer_binding_t _fragmentBindings[NVD_MAX_BUFFER_BINDINGS];
    __weak NVDMTLTexture *_fragmentTexture;
    __weak NVDMTLSamplerState *_fragmentSampler;
    BOOL _fragmentTextureSet, _fragmentSamplerSet;
    nvd_scissor_rect_t _scissor;
    nvd_viewport_t _viewport;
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
    if (texture.iosurface && ![commandBuffer useIOSurfaceRenderTarget:texture loadAction:a.loadAction]) {
        [super endEncoding];
        return nil;
    }
    _renderCommand = commandBuffer;
    _renderTarget = texture;
    _viewport = (nvd_viewport_t){0, 0, texture.width, texture.height, 0, 1};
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
    nvd_cmd_t cmd = { .type = (nvd_cmd_type_t)UINT32_MAX };
    [_renderCommand appendCommand:&cmd];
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
    if (_ended) return;
    if (!isfinite(vp.originX) || !isfinite(vp.originY) || !isfinite(vp.width) ||
        !isfinite(vp.height) || vp.width <= 0 || vp.height <= 0 ||
        !(vp.znear >= 0 && vp.znear <= 1 && vp.zfar >= 0 && vp.zfar <= 1)) {
        [self rejectDraw]; return;
    }
    _viewport = (nvd_viewport_t){vp.originX, vp.originY, vp.width, vp.height, vp.znear, vp.zfar};
}

- (void)setViewports:(const MTLViewport *)viewports count:(NSUInteger)count
{
    if (count != 1 || !viewports) { [self rejectDraw]; return; }
    [self setViewport:viewports[0]];
}

- (void)setScissorRects:(const MTLScissorRect *)rects count:(NSUInteger)count
{
    if (count != 1 || !rects) { [self rejectDraw]; return; }
    [self setScissorRect:rects[0]];
}

- (void)setScissorRect:(MTLScissorRect)rect
{
    if (_ended) return;
    if (rect.x > _renderTarget.width || rect.y > _renderTarget.height ||
        rect.width > _renderTarget.width - rect.x || rect.height > _renderTarget.height - rect.y) {
        [self rejectDraw];
        return;
    }
    _scissor = (nvd_scissor_rect_t){
        .x = (uint32_t)rect.x, .y = (uint32_t)rect.y,
        .width = (uint32_t)rect.width, .height = (uint32_t)rect.height,
        .enabled = true,
    };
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
    if (!buffers || !offsets || range.location > NVD_MAX_BUFFER_BINDINGS ||
        range.length > NVD_MAX_BUFFER_BINDINGS - range.location) { [self rejectDraw]; return; }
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
- (void)setFragmentTexture:(nullable id<MTLTexture>)texture atIndex:(NSUInteger)index
{
    if (_ended) return;
    if (index != 0 || (texture && (![texture isKindOfClass:[NVDMTLTexture class]] ||
        texture.device != _renderCommand.device))) {
        [self rejectDraw];
        return;
    }
    NVDMTLTexture *nvdTexture = (NVDMTLTexture *)texture;
    if (nvdTexture && (!nvdTexture.linearBuffer ||
        (nvdTexture.usage && !(nvdTexture.usage & MTLTextureUsageShaderRead)))) {
        [self rejectDraw];
        return;
    }
    _fragmentTexture = nvdTexture;
    _fragmentTextureSet = nvdTexture != nil;
    [_renderCommand retainResourceIfNeeded:nvdTexture];
}

- (void)setFragmentSamplerState:(nullable id<MTLSamplerState>)sampler atIndex:(NSUInteger)index
{
    if (_ended) return;
    if (index != 0 || (sampler && (![sampler isKindOfClass:[NVDMTLSamplerState class]] ||
        sampler.device != _renderCommand.device))) {
        [self rejectDraw];
        return;
    }
    _fragmentSampler = (NVDMTLSamplerState *)sampler;
    _fragmentSamplerSet = sampler != nil;
    [_renderCommand retainResourceIfNeeded:sampler];
}

- (void)drawPrimitives:(MTLPrimitiveType)type vertexStart:(NSUInteger)start vertexCount:(NSUInteger)count
{
    if (_ended || _invalid) return;
    if (!_renderPipeline || (type != MTLPrimitiveTypeTriangle && type != MTLPrimitiveTypeTriangleStrip) ||
        count > UINT32_MAX || start > UINT32_MAX - count) {
        [self rejectDraw]; return;
    }
    NVDMTLTexture *sample = _fragmentTexture;
    NVDMTLSamplerState *sampler = _fragmentSampler;
    if ((_fragmentTextureSet && !sample) || (_fragmentSamplerSet && !sampler)) {
        [self rejectDraw];
        return;
    }
    nvd_cmd_t cmd = {.type = NVD_CMD_DRAW_TRIANGLES};
    if (sample) {
        if (sample.iosurface && ![_renderCommand useIOSurfaceSampleTexture:sample]) {
            [self rejectDraw];
            return;
        }
        cmd.u.draw.fragment_sample = (nvd_fragment_sample_t){
            .buffer = sample.linearBuffer.backendBuffer,
            .offset = sample.bufferOffset,
            .width = (uint32_t)sample.width,
            .height = (uint32_t)sample.height,
            .row_pitch = (uint32_t)sample.linearRowPitch,
            .bgra = sample.pixelFormat == MTLPixelFormatBGRA8Unorm,
        };
    }
    if (sampler) {
        cmd.u.draw.fragment_sample.sampler = sampler.sampler;
        cmd.u.draw.fragment_sample.sampler_bound = true;
    }
    cmd.u.draw.target = (nvd_cmd_clear_color_t){ .buffer = _renderTarget.linearBuffer.backendBuffer,
        .offset = _renderTarget.bufferOffset, .width = (uint32_t)_renderTarget.width,
        .height = (uint32_t)_renderTarget.height, .row_pitch = (uint32_t)_renderTarget.linearRowPitch,
        .bgra = _renderTarget.pixelFormat == MTLPixelFormatBGRA8Unorm };
    cmd.u.draw.triangle_strip = type == MTLPrimitiveTypeTriangleStrip;
    cmd.u.draw.scissor = _scissor;
    cmd.u.draw.viewport = _viewport;
    cmd.u.draw.vertex = _renderPipeline.vertexShader;
    cmd.u.draw.fragment = _renderPipeline.fragmentShader;
    memcpy(cmd.u.draw.vertex_buffers, _vertexBindings, sizeof(_vertexBindings));
    memcpy(cmd.u.draw.fragment_buffers, _fragmentBindings, sizeof(_fragmentBindings));
    cmd.u.draw.first_vertex = (uint32_t)start; cmd.u.draw.vertex_count = (uint32_t)count;
    cmd.u.draw.premultiplied_alpha = _renderPipeline.premultipliedAlpha;
    [_renderCommand retainResourceIfNeeded:_renderPipeline];
    [_renderCommand appendCommand:&cmd];
}
- (void)drawPrimitives:(MTLPrimitiveType)type vertexStart:(NSUInteger)start vertexCount:(NSUInteger)count instanceCount:(NSUInteger)instances
{ if (instances != 1) { [self rejectDraw]; return; } [self drawPrimitives:type vertexStart:start vertexCount:count]; }
- (void)drawPrimitives:(MTLPrimitiveType)type vertexStart:(NSUInteger)start vertexCount:(NSUInteger)count instanceCount:(NSUInteger)instances baseInstance:(NSUInteger)base
{ if (base) { [self rejectDraw]; return; } [self drawPrimitives:type vertexStart:start vertexCount:count instanceCount:instances]; }
- (void)endEncoding {
    if (_ended) return;
    _ended = YES;
    [super endEncoding];
}
@end
