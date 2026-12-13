/* SPDX-License-Identifier: MIT
 *
 * Compute, blit and render command encoders.
 * All subclass _MTLCommandEncoder directly (same pattern as AppleParavirtGPUMetal).
 */

#import "NVDMTLPrivate.h"
#include "nvd_pushbuf.h"

#include <string.h>

@interface NVDMTLResource (NVDGraphicsAliasCheck)
- (BOOL)doesAliasResource:(id<MTLResource>)resource;
@end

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

// MTLTexture.h: restrict operations only when public access flags are
// specified. Preserve private usage bits on the texture for framework queries.
static BOOL allowsTextureAccess(MTLTextureUsage usage, MTLTextureUsage required)
{
    MTLTextureUsage access = usage & (MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite |
                                       MTLTextureUsageRenderTarget | MTLTextureUsageShaderAtomic);
    return !access || (access & required);
}

static void bindSampleTexture(NVDSampleState *state, NVDMTLCommandBuffer *command,
                              id<MTLTexture> texture, NSUInteger index)
{
    if (index >= NVD_MAX_TEXTURE_BINDINGS || (texture &&
        (![texture isKindOfClass:NVDMTLTexture.class] || texture.device != command.device ||
         !allowsTextureAccess(texture.usage, MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite)))) {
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
        MTLPixelFormat f = t.pixelFormat;
        if (t.textureType != MTLTextureType2D || !nvd_linear_texel_bytes(f)) return NO;
        MTLTextureSwizzleChannels swizzle = t.swizzle;
        out->textures[i] = (nvd_texture_binding_t){
            .buffer = t.linearBuffer.backendBuffer, .offset = t.bufferOffset,
            .width = (uint32_t)t.width, .height = (uint32_t)t.height,
            .row_pitch = (uint32_t)t.linearRowPitch,
            .pixel_format = (uint32_t)f, .swizzle = {swizzle.red, swizzle.green, swizzle.blue, swizzle.alpha},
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

- (void)dispatchThreadgroupsWithIndirectBuffer:(id<MTLBuffer>)indirectBuffer
                          indirectBufferOffset:(NSUInteger)indirectBufferOffset
                         threadsPerThreadgroup:(MTLSize)threadsPerThreadgroup
{
    if (_ended)
        return;
    if (![indirectBuffer isKindOfClass:[NVDMTLBuffer class]] ||
        indirectBuffer.device != self.device ||
        (indirectBufferOffset & 3U) != 0 ||
        indirectBufferOffset > indirectBuffer.length ||
        indirectBuffer.length - indirectBufferOffset < sizeof(MTLDispatchThreadgroupsIndirectArguments) ||
        !threadsPerThreadgroup.width || !threadsPerThreadgroup.height || !threadsPerThreadgroup.depth) {
        [_cmdBuf rejectEncoding];
        return;
    }
    [_cmdBuf retainResourceIfNeeded:indirectBuffer];
    const uint8_t *base = (const uint8_t *)indirectBuffer.contents;
    if (!base) {
        /* GPU-only private indirect buffer requires QMD indirect MME (wired post-merge). */
        [_cmdBuf rejectEncoding];
        return;
    }
    MTLDispatchThreadgroupsIndirectArguments args;
    memcpy(&args, base + indirectBufferOffset, sizeof(args));
    if (!args.threadgroupsPerGrid[0] || !args.threadgroupsPerGrid[1] || !args.threadgroupsPerGrid[2])
        return; /* Metal spec: zero-dimension indirect grid is a valid no-op. */
    [self encodeDispatchWithGrid:MTLSizeMake(args.threadgroupsPerGrid[0],
                                             args.threadgroupsPerGrid[1],
                                             args.threadgroupsPerGrid[2])
                     threadgroup:threadsPerThreadgroup
                 dispatchThreads:NO];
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

- (void)updateFence:(id<MTLFence>)fence
{ if (!_ended) [_cmdBuf encodeFence:fence render:NO]; }
- (void)waitForFence:(id<MTLFence>)fence
{ if (!_ended) [_cmdBuf encodeFence:fence render:NO]; }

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
        ![destinationBuffer isKindOfClass:[NVDMTLBuffer class]] ||
        sourceBuffer.device != self.device || destinationBuffer.device != self.device ||
        sourceOffset > sourceBuffer.length || size > sourceBuffer.length - sourceOffset ||
        destinationOffset > destinationBuffer.length || size > destinationBuffer.length - destinationOffset) {
        [_cmdBuf rejectEncoding];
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
    if (_ended) return;
    if (![buffer isKindOfClass:NVDMTLBuffer.class] || buffer.device != self.device ||
        !validBindingRange(range, buffer.length)) {
        [_cmdBuf rejectEncoding]; return;
    }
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

- (BOOL)validTexture:(id<MTLTexture>)texture
{
    return [texture isKindOfClass:NVDMTLTexture.class] && texture.device == self.device &&
        texture.sampleCount == 1 && texture.storageMode != MTLStorageModeMemoryless;
}

- (void)synchronizeResource:(id<MTLResource>)resource
{
    if (_ended) return;
    if ((![resource isKindOfClass:NVDMTLBuffer.class] && ![resource isKindOfClass:NVDMTLTexture.class]) ||
        resource.device != self.device || resource.storageMode == MTLStorageModeMemoryless) {
        [_cmdBuf rejectEncoding]; return;
    }
    // Managed storage uses a single mapping. Flush writes before the backend
    // completion fence makes the mapping visible to subsequent host transfers.
    [_cmdBuf retainResourceIfNeeded:resource];
    nvd_cmd_t cmd = {.type = NVD_CMD_MEMORY_BARRIER};
    cmd.u.barrier.scope = MTLBarrierScopeBuffers | MTLBarrierScopeTextures;
    cmd.u.barrier.render = [resource isKindOfClass:NVDMTLTexture.class];
    [_cmdBuf appendCommand:&cmd];
}

- (void)synchronizeTexture:(id<MTLTexture>)texture slice:(NSUInteger)slice level:(NSUInteger)level
{
    if (_ended) return;
    if (![self validTexture:texture] || slice >= [(NVDMTLTexture *)texture sliceCount] ||
        level >= texture.mipmapLevelCount) {
        [_cmdBuf rejectEncoding]; return;
    }
    [self synchronizeResource:texture];
}

// MTLBlitCommandEncoder.h selects one aspect of Depth32Float_Stencil8.
// The host representation follows Mesa util/format/u_format_zs.c,
// util_format_z32_float_s8x24_uint_pack_{z_float,s_8uint}.
static BOOL transferAspect(NVDMTLTexture *texture, MTLRegion region, NSUInteger level, NSUInteger slice,
                           uint8_t *bytes, NSUInteger row, NSUInteger image, BOOL upload, BOOL stencil)
{
    NSUInteger width = region.size.width, component = stencil ? 1 : sizeof(float);
    uint8_t *packed = malloc(width * 8);
    if (!packed) return NO;
    BOOL ok = YES;
    for (NSUInteger k = 0; ok && k < region.size.depth; k++) {
        for (NSUInteger j = 0; ok && j < region.size.height; j++) {
            MTLRegion line = MTLRegionMake3D(region.origin.x, region.origin.y+j, region.origin.z+k, width, 1, 1);
            ok = [texture transfer:line level:level slice:slice bytes:packed row:width*8 image:0 upload:NO];
            if (!ok) break;
            uint8_t *external = bytes + k*image + j*row;
            for (NSUInteger i = 0; i < width; i++) {
                uint8_t *pixel = packed + i*8 + (stencil ? 4 : 0);
                if (upload) memcpy(pixel, external + i*component, component);
                else memcpy(external + i*component, pixel, component);
            }
            if (upload)
                ok = [texture transfer:line level:level slice:slice bytes:packed row:width*8 image:0 upload:YES];
        }
    }
    free(packed);
    return ok;
}

// Validate the last addressed byte, excluding padding after the last row.
// Private buffers are copied through GPU-visible staging, preserving row gaps.
- (void)transferBuffer:(id<MTLBuffer>)buffer offset:(NSUInteger)offset row:(NSUInteger)row
                 image:(NSUInteger)image texture:(NVDMTLTexture *)texture slice:(NSUInteger)slice
                 level:(NSUInteger)level region:(MTLRegion)region upload:(BOOL)upload options:(MTLBlitOption)options
{
    if (_ended) return;
    BOOL stencil = options == MTLBlitOptionStencilFromDepthStencil;
    if (![self validTexture:texture] || ![buffer isKindOfClass:NVDMTLBuffer.class] ||
        (options && (texture.pixelFormat != MTLPixelFormatDepth32Float_Stencil8 ||
                     (!stencil && options != MTLBlitOptionDepthFromDepthStencil))) ||
        buffer.device != self.device || offset > buffer.length ||
        ![texture validRegion:region level:level slice:slice] ||
        (upload && texture.linearBuffer.importedSurface)) {
        [_cmdBuf rejectEncoding]; return;
    }
    MTLSize size = region.size;
    NSUInteger span = size.width * (options ? (stencil ? 1 : sizeof(float)) : texture.texelBytes);
    if (!row && size.height == 1) row = span;
    if (row < span || row > NSUIntegerMax / size.height ||
        (size.depth > 1 && (image < row * size.height || image > NSUIntegerMax / size.depth))) {
        [_cmdBuf rejectEncoding]; return;
    }
    NSUInteger extent = (size.depth - 1) * image + (size.height - 1) * row + span;
    if (extent > buffer.length - offset) { [_cmdBuf rejectEncoding]; return; }

    NVDMTLBuffer *linear = texture.linearBuffer;
    if (linear && !texture.iosurface && !linear.contents) {
        NSUInteger start = texture.bufferOffset + region.origin.y * texture.linearRowPitch +
                           region.origin.x * texture.texelBytes;
        [_cmdBuf retainResourceIfNeeded:texture];
        for (NSUInteger y = 0; y < size.height; y++) {
            NSUInteger a = offset + y * row, b = start + y * texture.linearRowPitch;
            [self copyFromBuffer:upload ? buffer : linear sourceOffset:upload ? a : b
                        toBuffer:upload ? linear : buffer destinationOffset:upload ? b : a size:span];
        }
        return;
    }
    id<MTLBuffer> mapped = buffer;
    NSUInteger base = offset;
    if (!buffer.contents) {
        mapped = [self.device newBufferWithLength:extent options:MTLResourceStorageModeShared];
        if (!mapped.contents) { [_cmdBuf rejectEncoding]; return; }
        base = 0;
        if (upload) [self copyFromBuffer:buffer sourceOffset:offset toBuffer:mapped destinationOffset:0 size:extent];
    }
    [_cmdBuf appendTransfer:^BOOL{
        uint8_t *bytes = (uint8_t *)mapped.contents + base;
        BOOL ok = options ? transferAspect(texture, region, level, slice, bytes, row, image, upload, stencil) :
            [texture transfer:region level:level slice:slice bytes:bytes row:row image:image upload:upload];
        if (ok && !upload) [mapped didModifyRange:NSMakeRange(base, extent)];
        return ok;
    }];
    if (!upload && mapped != buffer) {
        for (NSUInteger z = 0; z < size.depth; z++) {
            for (NSUInteger y = 0; y < size.height; y++) {
                NSUInteger pos = z * image + y * row;
                [self copyFromBuffer:mapped sourceOffset:pos toBuffer:buffer destinationOffset:offset + pos size:span];
            }
        }
    }
}

- (void)copyFromBuffer:(id<MTLBuffer>)src sourceOffset:(NSUInteger)offset sourceBytesPerRow:(NSUInteger)row
    sourceBytesPerImage:(NSUInteger)image sourceSize:(MTLSize)size toTexture:(id<MTLTexture>)dst
    destinationSlice:(NSUInteger)slice destinationLevel:(NSUInteger)level destinationOrigin:(MTLOrigin)origin
{
    [self copyFromBuffer:src sourceOffset:offset sourceBytesPerRow:row sourceBytesPerImage:image sourceSize:size
        toTexture:dst destinationSlice:slice destinationLevel:level destinationOrigin:origin options:MTLBlitOptionNone];
}

- (void)copyFromBuffer:(id<MTLBuffer>)src sourceOffset:(NSUInteger)offset sourceBytesPerRow:(NSUInteger)row
    sourceBytesPerImage:(NSUInteger)image sourceSize:(MTLSize)size toTexture:(id<MTLTexture>)dst
    destinationSlice:(NSUInteger)slice destinationLevel:(NSUInteger)level destinationOrigin:(MTLOrigin)origin
    options:(MTLBlitOption)options
{
    [self transferBuffer:src offset:offset row:row image:image texture:(NVDMTLTexture *)dst slice:slice
        level:level region:(MTLRegion){origin, size} upload:YES options:options];
}

- (void)copyFromTexture:(id<MTLTexture>)src sourceSlice:(NSUInteger)slice sourceLevel:(NSUInteger)level
    sourceOrigin:(MTLOrigin)origin sourceSize:(MTLSize)size toBuffer:(id<MTLBuffer>)dst
    destinationOffset:(NSUInteger)offset destinationBytesPerRow:(NSUInteger)row destinationBytesPerImage:(NSUInteger)image
{
    [self copyFromTexture:src sourceSlice:slice sourceLevel:level sourceOrigin:origin sourceSize:size
        toBuffer:dst destinationOffset:offset destinationBytesPerRow:row destinationBytesPerImage:image
        options:MTLBlitOptionNone];
}

- (void)copyFromTexture:(id<MTLTexture>)src sourceSlice:(NSUInteger)slice sourceLevel:(NSUInteger)level
    sourceOrigin:(MTLOrigin)origin sourceSize:(MTLSize)size toBuffer:(id<MTLBuffer>)dst
    destinationOffset:(NSUInteger)offset destinationBytesPerRow:(NSUInteger)row destinationBytesPerImage:(NSUInteger)image
    options:(MTLBlitOption)options
{
    [self transferBuffer:dst offset:offset row:row image:image texture:(NVDMTLTexture *)src slice:slice
        level:level region:(MTLRegion){origin, size} upload:NO options:options];
}

- (void)copyFromTexture:(id<MTLTexture>)source sourceSlice:(NSUInteger)ss sourceLevel:(NSUInteger)sl
    sourceOrigin:(MTLOrigin)so sourceSize:(MTLSize)size toTexture:(id<MTLTexture>)destination
    destinationSlice:(NSUInteger)ds destinationLevel:(NSUInteger)dl destinationOrigin:(MTLOrigin)origin
{
    if (_ended) return;
    NVDMTLTexture *src = (NVDMTLTexture *)source, *dst = (NVDMTLTexture *)destination;
    MTLRegion from = {so, size}, to = {origin, size};
    if (![self validTexture:src] || ![self validTexture:dst] || src.pixelFormat != dst.pixelFormat ||
        ![src validRegion:from level:sl slice:ss] || ![dst validRegion:to level:dl slice:ds] ||
        dst.linearBuffer.importedSurface) {
        [_cmdBuf rejectEncoding]; return;
    }
    NSUInteger row = size.width * src.texelBytes, image = row * size.height;
    if ((src.linearBuffer && !src.linearBuffer.contents) || (dst.linearBuffer && !dst.linearBuffer.contents)) {
        id<MTLBuffer> staging = [self.device newBufferWithLength:image * size.depth options:MTLResourceStorageModeShared];
        [self transferBuffer:staging offset:0 row:row image:image texture:src slice:ss level:sl
                      region:from upload:NO options:0];
        [self transferBuffer:staging offset:0 row:row image:image texture:dst slice:ds level:dl
                      region:to upload:YES options:0];
        return;
    }
    [_cmdBuf appendTransfer:^BOOL{
        void *pixels = malloc(image * size.depth);
        BOOL ok = pixels && [src transfer:from level:sl slice:ss bytes:pixels row:row image:image upload:NO] &&
            [dst transfer:to level:dl slice:ds bytes:pixels row:row image:image upload:YES];
        free(pixels);
        return ok;
    }];
}

static BOOL equalSize(MTLSize a, MTLSize b)
{
    return a.width == b.width && a.height == b.height && a.depth == b.depth;
}

- (void)copyFromTexture:(id<MTLTexture>)source sourceSlice:(NSUInteger)ss sourceLevel:(NSUInteger)sl
    toTexture:(id<MTLTexture>)destination destinationSlice:(NSUInteger)ds destinationLevel:(NSUInteger)dl
    sliceCount:(NSUInteger)slices levelCount:(NSUInteger)levels
{
    if (_ended) return;
    NVDMTLTexture *src = (NVDMTLTexture *)source, *dst = (NVDMTLTexture *)destination;
    if (![self validTexture:src] || ![self validTexture:dst] || !levels || !slices ||
        !validBindingRange(NSMakeRange(ss, slices), src.sliceCount) ||
        !validBindingRange(NSMakeRange(ds, slices), dst.sliceCount) ||
        !validBindingRange(NSMakeRange(sl, levels), src.mipmapLevelCount) ||
        !validBindingRange(NSMakeRange(dl, levels), dst.mipmapLevelCount) ||
        !equalSize([src sizeAtLevel:sl], [dst sizeAtLevel:dl])) {
        [_cmdBuf rejectEncoding]; return;
    }
    for (NSUInteger l = 0; l < levels; l++)
        for (NSUInteger i = 0; i < slices; i++)
            [self copyFromTexture:src sourceSlice:ss+i sourceLevel:sl+l sourceOrigin:MTLOriginMake(0,0,0)
                sourceSize:[src sizeAtLevel:sl+l] toTexture:dst destinationSlice:ds+i destinationLevel:dl+l
                destinationOrigin:MTLOriginMake(0,0,0)];
}

- (void)copyFromTexture:(id<MTLTexture>)source toTexture:(id<MTLTexture>)destination
{
    if (_ended) return;
    NVDMTLTexture *src = (NVDMTLTexture *)source, *dst = (NVDMTLTexture *)destination;
    if (![self validTexture:src] || ![self validTexture:dst]) { [_cmdBuf rejectEncoding]; return; }
    // MTLBlitCommandEncoder.h chooses the largest matching pair of mips.
    NSUInteger sl = 0, dl = 0;
    while (sl < src.mipmapLevelCount && !equalSize([src sizeAtLevel:sl], [dst sizeAtLevel:0])) sl++;
    if (sl == src.mipmapLevelCount) {
        sl = 0;
        while (dl < dst.mipmapLevelCount && !equalSize([src sizeAtLevel:0], [dst sizeAtLevel:dl])) dl++;
    }
    [self copyFromTexture:src sourceSlice:0 sourceLevel:sl toTexture:dst destinationSlice:0 destinationLevel:dl
        sliceCount:MIN(src.sliceCount, dst.sliceCount) levelCount:MIN(src.mipmapLevelCount-sl, dst.mipmapLevelCount-dl)];
}

// Host box filter for the packed color formats. Include the last source
// texel for odd dimensions and filter sRGB color channels in linear light.
static BOOL generateLevel(NVDMTLTexture *t, NSUInteger slice, NSUInteger level, NSUInteger component, BOOL srgb)
{
    MTLSize a = [t sizeAtLevel:level - 1], b = [t sizeAtLevel:level];
    NSUInteger bytes = t.texelBytes, channels = bytes / component;
    NSUInteger row = a.width * bytes, image = a.height * row;
    uint8_t *pixels = malloc(image * a.depth);
    if (!pixels) return NO;
    BOOL ok = [t transfer:(MTLRegion){{0,0,0},a} level:level-1 slice:slice
                    bytes:pixels row:row image:image upload:NO];
    // Compact the result in place. Each output precedes every unread input.
    for (NSUInteger z = 0; ok && z < b.depth; z++)
        for (NSUInteger y = 0; y < b.height; y++)
            for (NSUInteger x = 0; x < b.width; x++) {
                float sum[4] = {0};
                unsigned samples = 0;
                for (NSUInteger k = z*a.depth/b.depth; k < (z+1)*a.depth/b.depth; k++)
                    for (NSUInteger j = y*a.height/b.height; j < (y+1)*a.height/b.height; j++)
                        for (NSUInteger i = x*a.width/b.width; i < (x+1)*a.width/b.width; i++) {
                            uint8_t *p = pixels + k*image + j*row + i*bytes;
                            for (NSUInteger c = 0; c < channels; c++) {
                                float v = component == 4 ? ((float *)p)[c] :
                                    component == 2 ? ((__fp16 *)p)[c] : p[c] / 255.0f;
                                if (srgb && c < 3)
                                    v = v <= 0.04045f ? v/12.92f : powf((v+0.055f)/1.055f, 2.4f);
                                sum[c] += v;
                            }
                            samples++;
                        }
                uint8_t *out = pixels + ((z*b.height + y)*b.width + x)*bytes;
                for (NSUInteger c = 0; c < channels; c++) {
                    float v = sum[c] / samples;
                    if (srgb && c < 3)
                        v = v <= 0.0031308f ? v*12.92f : 1.055f*powf(v, 1/2.4f)-0.055f;
                    if (component == 4) ((float *)out)[c] = v;
                    else if (component == 2) ((__fp16 *)out)[c] = v;
                    else out[c] = (uint8_t)lroundf(v * 255);
                }
            }
    if (ok) ok = [t transfer:(MTLRegion){{0,0,0},b} level:level slice:slice bytes:pixels
                         row:b.width*bytes image:b.width*b.height*bytes upload:YES];
    free(pixels);
    return ok;
}

- (void)generateMipmapsForTexture:(id<MTLTexture>)texture
{
    if (_ended) return;
    if (![self validTexture:texture]) { [_cmdBuf rejectEncoding]; return; }
    if (texture.mipmapLevelCount == 1) return;
    NVDMTLTexture *t = (NVDMTLTexture *)texture;
    NSUInteger component = 1;
    BOOL srgb = NO;
    switch (t.pixelFormat) {
        case MTLPixelFormatR8Unorm: case MTLPixelFormatRG8Unorm:
        case MTLPixelFormatRGBA8Unorm: case MTLPixelFormatBGRA8Unorm: break;
        case MTLPixelFormatRGBA8Unorm_sRGB: case MTLPixelFormatBGRA8Unorm_sRGB: srgb = YES; break;
        case MTLPixelFormatR16Float: case MTLPixelFormatRG16Float: case MTLPixelFormatRGBA16Float: component = 2; break;
        case MTLPixelFormatR32Float: case MTLPixelFormatRG32Float: case MTLPixelFormatRGBA32Float: component = 4; break;
        default: [_cmdBuf rejectEncoding]; return;
    }
    [_cmdBuf appendTransfer:^BOOL{
        for (NSUInteger s = 0; s < t.sliceCount; s++)
            for (NSUInteger l = 1; l < t.mipmapLevelCount; l++)
                if (!generateLevel(t, s, l, component, srgb)) return NO;
        return YES;
    }];
}

- (void)updateFence:(id<MTLFence>)fence
{ if (!_ended) [_cmdBuf encodeFence:fence render:NO]; }
- (void)waitForFence:(id<MTLFence>)fence
{ if (!_ended) [_cmdBuf encodeFence:fence render:NO]; }

- (void)endEncoding
{
    if (_ended)
        return;
    _ended = YES;
    [super endEncoding];
}

@end

/* Graphics encoder supporting MRT (up to 8 color targets), depth/stencil
 * attachments & state, vertex/fragment sampling, all 5 direct topologies,
 * indirect draws, and visibility queries. */
enum { VertexTextures = 128 };

static nvd_stencil_face_state_t
nvdStencilFaceFromMTL(MTLStencilDescriptor * _Nullable desc)
{
    if (!desc) {
        return (nvd_stencil_face_state_t){
            .compare = NVD_CMP_ALWAYS,
            .fail_op = NVD_STENCIL_KEEP,
            .depth_fail_op = NVD_STENCIL_KEEP,
            .pass_op = NVD_STENCIL_KEEP,
            .read_mask = 0xFF,
            .write_mask = 0xFF,
        };
    }
    return (nvd_stencil_face_state_t){
        .compare = (nvd_compare_func_t)desc.stencilCompareFunction,
        .fail_op = (nvd_stencil_op_t)desc.stencilFailureOperation,
        .depth_fail_op = (nvd_stencil_op_t)desc.depthFailureOperation,
        .pass_op = (nvd_stencil_op_t)desc.depthStencilPassOperation,
        .read_mask = (uint8_t)desc.readMask,
        .write_mask = (uint8_t)desc.writeMask,
    };
}

static BOOL
nvdStencilFaceActive(MTLStencilDescriptor * _Nullable desc)
{
    if (!desc) return NO;
    return desc.stencilCompareFunction != MTLCompareFunctionAlways ||
           desc.stencilFailureOperation != MTLStencilOperationKeep ||
           desc.depthFailureOperation != MTLStencilOperationKeep ||
           desc.depthStencilPassOperation != MTLStencilOperationKeep;
}

@implementation NVDMTLRenderCommandEncoder {
    NVDMTLCommandBuffer *_renderCommand;
    BOOL _ended, _invalid;
    NVDMTLTexture *_colorTargets[NVD_MAX_COLOR_TARGETS];
    NSUInteger _colorTargetCount;
    NVDMTLTexture *_depthTarget;
    NVDMTLTexture *_stencilTarget;
    MTLLoadAction _depthLoadAction, _stencilLoadAction;
    MTLStoreAction _depthStoreAction, _stencilStoreAction;
    double _clearDepth;
    uint32_t _clearStencil;
    NSUInteger _passWidth, _passHeight;
    NVDMTLRenderPipelineState *_renderPipeline;
    NVDMTLDepthStencilState *_depthStencilState;
    nvd_buffer_binding_t _vertexBindings[NVD_MAX_BUFFER_BINDINGS];
    nvd_buffer_binding_t _fragmentBindings[NVD_MAX_BUFFER_BINDINGS];
    __weak NVDMTLTexture *_extraVertexTextures[VertexTextures];
    NVDSampleState _vertexSamples;
    NVDSampleState _samples;
    nvd_render_state_t _state;
    MTLVisibilityResultMode _visibilityMode;
    NVDMTLBuffer *_visibilityBuffer;
    NSUInteger _visibilityOffset;
    NSUInteger _visibilityBufferLength;
}

- (nullable instancetype)initWithNVDCommandBuffer:(NVDMTLCommandBuffer *)commandBuffer
                                      descriptor:(MTLRenderPassDescriptor *)d
{
    if (!commandBuffer) return nil;
    self = [super initWithCommandBuffer:commandBuffer];
    if (!self) return nil;
    _renderCommand = commandBuffer;

    // RenderBox 7.4.25 +0x614a caches IMPs even for a nil receiver, then
    // +0x14e30d calls the scissor IMP directly. Keep the encoder alive until
    // endEncoding and reject the entire batch before any clear or draw.
    NSString *failure = nil;
    NSUInteger passW = 0, passH = 0;
    NSUInteger activeCount = 0;

    for (unsigned i = 0; !failure && i < NVD_MAX_COLOR_TARGETS; i++) {
        MTLRenderPassColorAttachmentDescriptor *a = d.colorAttachments[i];
        id<MTLTexture> rawTex = a.texture;
        if (!rawTex) continue;
        NVDMTLTexture *texture = (NVDMTLTexture *)rawTex;
        if (![texture isKindOfClass:NVDMTLTexture.class] || texture.device != commandBuffer.device) {
            failure = @"Missing or foreign color attachment";
            break;
        }
        if (!texture.linearBuffer || texture.textureType != MTLTextureType2D ||
            !nvd_nil_color_target(texture.pixelFormat) || a.level || a.slice || a.depthPlane ||
            !allowsTextureAccess(texture.usage, MTLTextureUsageRenderTarget)) {
            failure = @"Unsupported color target, subresource or usage";
            break;
        }
        if (a.resolveTexture) {
            failure = @"Unsupported resolve attachment";
            break;
        }
        if ((a.loadAction != MTLLoadActionClear && a.loadAction != MTLLoadActionLoad &&
             a.loadAction != MTLLoadActionDontCare) ||
            (a.storeAction != MTLStoreActionStore && a.storeAction != MTLStoreActionDontCare)) {
            failure = @"Unsupported render pass load or store action";
            break;
        }
        if (passW && (texture.width != passW || texture.height != passH)) {
            failure = @"Mismatched color attachment dimensions";
            break;
        }
        /* Reject aliased/duplicate color attachments within the same render pass. */
        for (unsigned j = 0; j < i; j++) {
            if (_colorTargets[j] && [texture doesAliasResource:_colorTargets[j]]) {
                failure = @"Duplicate or aliased color attachments in render pass";
                break;
            }
        }
        if (failure) break;
        if (texture.iosurface &&
            ![commandBuffer useIOSurfaceRenderTarget:texture loadAction:a.loadAction storeAction:a.storeAction]) {
            failure = @"Conflicting IOSurface usage in render pass";
            break;
        }
        passW = texture.width;
        passH = texture.height;
        _colorTargets[i] = texture;
        activeCount = i + 1;
    }

    MTLRenderPassDepthAttachmentDescriptor *da = d.depthAttachment;
    if (!failure && da.texture) {
        NVDMTLTexture *dtex = (NVDMTLTexture *)da.texture;
        if (![dtex isKindOfClass:NVDMTLTexture.class] || dtex.device != commandBuffer.device ||
            !nvd_nil_format_has_depth((uint32_t)dtex.pixelFormat) ||
            !nvd_nil_zt_format((uint32_t)dtex.pixelFormat) ||
            !allowsTextureAccess(dtex.usage, MTLTextureUsageRenderTarget) ||
            da.resolveTexture ||
            (da.loadAction != MTLLoadActionClear && da.loadAction != MTLLoadActionLoad &&
             da.loadAction != MTLLoadActionDontCare) ||
            (da.storeAction != MTLStoreActionStore && da.storeAction != MTLStoreActionDontCare)) {
            failure = @"Unsupported depth attachment, format or action";
        } else if (passW && (dtex.width != passW || dtex.height != passH)) {
            failure = @"Mismatched depth attachment dimensions";
        } else {
            passW = dtex.width;
            passH = dtex.height;
            _depthTarget = dtex;
            _depthLoadAction = da.loadAction;
            _depthStoreAction = da.storeAction;
            _clearDepth = da.clearDepth;
        }
    }

    MTLRenderPassStencilAttachmentDescriptor *sa = d.stencilAttachment;
    if (!failure && sa.texture) {
        NVDMTLTexture *stex = (NVDMTLTexture *)sa.texture;
        if (![stex isKindOfClass:NVDMTLTexture.class] || stex.device != commandBuffer.device ||
            !nvd_nil_format_has_stencil((uint32_t)stex.pixelFormat) ||
            !nvd_nil_zt_format((uint32_t)stex.pixelFormat) ||
            !allowsTextureAccess(stex.usage, MTLTextureUsageRenderTarget) ||
            sa.resolveTexture ||
            (sa.loadAction != MTLLoadActionClear && sa.loadAction != MTLLoadActionLoad &&
             sa.loadAction != MTLLoadActionDontCare) ||
            (sa.storeAction != MTLStoreActionStore && sa.storeAction != MTLStoreActionDontCare)) {
            failure = @"Unsupported stencil attachment, format or action";
        } else if (passW && (stex.width != passW || stex.height != passH)) {
            failure = @"Mismatched stencil attachment dimensions";
        } else {
            passW = stex.width;
            passH = stex.height;
            _stencilTarget = stex;
            _stencilLoadAction = sa.loadAction;
            _stencilStoreAction = sa.storeAction;
            _clearStencil = sa.clearStencil;
        }
    }

    if (!failure && !activeCount && !_depthTarget && !_stencilTarget)
        failure = @"Missing or foreign color attachment";

    if (failure) {
        _invalid = YES;
        [commandBuffer rejectRenderPass:failure];
        return self;
    }

    _colorTargetCount = activeCount;
    _passWidth = passW;
    _passHeight = passH;
    _state.viewport_count = 1;
    _state.viewports[0] = (nvd_viewport_t){0, 0, (float)passW, (float)passH, 0, 1};
    if ([d.visibilityResultBuffer isKindOfClass:NVDMTLBuffer.class] &&
        d.visibilityResultBuffer.device == commandBuffer.device) {
        _visibilityBuffer = (NVDMTLBuffer *)d.visibilityResultBuffer;
        _visibilityBufferLength = _visibilityBuffer.length;
        [commandBuffer retainResourceIfNeeded:_visibilityBuffer];
    }
    if (_depthTarget) [commandBuffer retainResourceIfNeeded:_depthTarget];
    if (_stencilTarget && _stencilTarget != _depthTarget)
        [commandBuffer retainResourceIfNeeded:_stencilTarget];

    for (unsigned i = 0; i < _colorTargetCount; i++) {
        NVDMTLTexture *texture = _colorTargets[i];
        if (!texture) continue;
        [commandBuffer retainResourceIfNeeded:texture];
        MTLRenderPassColorAttachmentDescriptor *a = d.colorAttachments[i];
        if (a.loadAction != MTLLoadActionClear)
            continue;
        nvd_cmd_t cmd = { .type = NVD_CMD_CLEAR_COLOR };
        cmd.u.clear_color.buffer = texture.linearBuffer.backendBuffer;
        cmd.u.clear_color.offset = texture.bufferOffset;
        cmd.u.clear_color.width = (uint32_t)texture.width;
        cmd.u.clear_color.height = (uint32_t)texture.height;
        cmd.u.clear_color.row_pitch = (uint32_t)texture.linearRowPitch;
        cmd.u.clear_color.pixel_format = (uint32_t)texture.pixelFormat;
        cmd.u.clear_color.color[0] = (float)a.clearColor.red;
        cmd.u.clear_color.color[1] = (float)a.clearColor.green;
        cmd.u.clear_color.color[2] = (float)a.clearColor.blue;
        cmd.u.clear_color.color[3] = (float)a.clearColor.alpha;
        [commandBuffer appendCommand:&cmd];
    }
    return self;
}

- (nvd_depth_stencil_state_t)depthStencilHardwareState
{
    nvd_depth_stencil_state_t ds = {0};
    if (!_depthStencilState) {
        ds.depth_compare = NVD_CMP_ALWAYS;
        ds.front = nvdStencilFaceFromMTL(nil);
        ds.back = nvdStencilFaceFromMTL(nil);
        return ds;
    }
    ds.depth_compare = (nvd_compare_func_t)_depthStencilState.depthCompareFunction;
    ds.depth_write_enable = _depthStencilState.depthWriteEnabled ? true : false;
    ds.depth_test_enable = (ds.depth_write_enable || ds.depth_compare != NVD_CMP_ALWAYS);
    ds.front = nvdStencilFaceFromMTL(_depthStencilState.frontFaceStencil);
    ds.back = nvdStencilFaceFromMTL(_depthStencilState.backFaceStencil);
    ds.stencil_test_enable = (nvdStencilFaceActive(_depthStencilState.frontFaceStencil) ||
                              nvdStencilFaceActive(_depthStencilState.backFaceStencil)) ? true : false;
    return ds;
}

- (nvd_visibility_query_t)visibilityQueryState
{
    nvd_visibility_query_t q = { .mode = (nvd_visibility_mode_t)_visibilityMode };
    if (_visibilityMode != MTLVisibilityResultModeDisabled && _visibilityBuffer)
        q.report_gpu_va = _visibilityBuffer.gpuAddress + _visibilityOffset;
    return q;
}

- (void)rejectDraw
{
    if (_invalid || _ended) return;
    _invalid = YES;
    [_renderCommand rejectEncoding];
}
- (void)setRenderPipelineState:(id<MTLRenderPipelineState>)state {
    if (_ended || _invalid) return;
    if (![state isKindOfClass:[NVDMTLRenderPipelineState class]] || state.device != _renderCommand.device) {
        [self rejectDraw]; return;
    }
    NVDMTLRenderPipelineState *pso = (NVDMTLRenderPipelineState *)state;
    if (_colorTargets[0] && pso.pixelFormat != _colorTargets[0].pixelFormat) {
        [self rejectDraw]; return;
    }
    if (_depthTarget && pso.depthAttachmentPixelFormat != MTLPixelFormatInvalid &&
        pso.depthAttachmentPixelFormat != _depthTarget.pixelFormat) {
        [self rejectDraw]; return;
    }
    if (_stencilTarget && pso.stencilAttachmentPixelFormat != MTLPixelFormatInvalid &&
        pso.stencilAttachmentPixelFormat != _stencilTarget.pixelFormat) {
        [self rejectDraw]; return;
    }
    _renderPipeline = pso;
}
- (void)bindBuffer:(id<MTLBuffer>)buffer offset:(NSUInteger)offset index:(NSUInteger)index fragment:(BOOL)fragment {
    if (_ended || _invalid) return;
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
        if (r.x > _passWidth || r.y > _passHeight ||
            r.width > _passWidth - r.x || r.height > _passHeight - r.y) {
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
    if (_ended || _invalid) return;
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
         (!_visibilityBuffer || offset > _visibilityBufferLength || _visibilityBufferLength - offset < 8))) {
        [self rejectDraw]; return;
    }
    _visibilityMode = mode;
    _visibilityOffset = offset;
}

- (void)setDepthStencilState:(nullable id<MTLDepthStencilState>)state
{
    if (_ended || _invalid) return;
    if (state && (![state isKindOfClass:[NVDMTLDepthStencilState class]] ||
                  state.device != _renderCommand.device)) {
        [self rejectDraw];
        return;
    }
    // Without attachment textures neither test nor writes affect a draw.
    // Keep the binding independent of the dynamic stencil references.
    _depthStencilState = (NVDMTLDepthStencilState *)state;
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
        texture.device != _renderCommand.device ||
        !allowsTextureAccess(texture.usage, MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite)))) {
        [self rejectDraw]; return;
    }
    _extraVertexTextures[index] = (NVDMTLTexture *)texture;
    if (index < NVD_MAX_TEXTURE_BINDINGS)
        bindSampleTexture(&_vertexSamples, _renderCommand, texture, index);
    else
        [_renderCommand retainResourceIfNeeded:texture];
}

- (void)bindSampler:(id<MTLSamplerState>)sampler index:(NSUInteger)index fragment:(BOOL)fragment
{
    if (_ended || _invalid) return;
    if (fragment) {
        bindSamplerState(&_samples, _renderCommand, sampler, index);
        return;
    }
    bindSamplerState(&_vertexSamples, _renderCommand, sampler, index);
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

// Metal.framework 25G342 MTLRenderCommandEncoderSPI, v48@0:8@16Q24@32Q40.
// The two indices are independent, just as for the individual setters.
- (void)setFragmentTexture:(nullable id<MTLTexture>)texture atTextureIndex:(NSUInteger)textureIndex
              samplerState:(nullable id<MTLSamplerState>)sampler atSamplerIndex:(NSUInteger)samplerIndex
{
    [self setFragmentTexture:texture atIndex:textureIndex];
    [self setFragmentSamplerState:sampler atIndex:samplerIndex];
}

// MTLRenderCommandEncoder.h places tables in the buffer binding space.
// NVDMTLDevice reports no render function pointers. A nil table unbinds.
- (void)setFragmentVisibleFunctionTable:(nullable id<MTLVisibleFunctionTable>)table
                         atBufferIndex:(NSUInteger)index
{
    if (table) [self rejectDraw];
    else [self setFragmentBuffer:nil offset:0 atIndex:index];
}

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
    if (!_renderPipeline || type > MTLPrimitiveTypeTriangleStrip ||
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
    /* Snapshot vertex-stage textures & samplers and merge non-overlapping slots
     * into the Turing graphics TIC/TSC pool (shared across VS and FS stages). */
    nvd_sample_bindings_t vertexSamples = {0};
    if (!snapshotSamples(&_vertexSamples, _renderCommand, &vertexSamples)) {
        [self rejectDraw]; return;
    }
    for (uint32_t mask = vertexSamples.texture_mask; mask; mask &= mask - 1) {
        unsigned i = __builtin_ctz(mask);
        if (!(cmd.u.draw.samples.texture_mask & (1U << i))) {
            cmd.u.draw.samples.texture_mask |= (1U << i);
            cmd.u.draw.samples.textures[i] = vertexSamples.textures[i];
        }
    }
    for (uint32_t mask = vertexSamples.sampler_mask; mask; mask &= mask - 1) {
        unsigned i = __builtin_ctz(mask);
        if (!(cmd.u.draw.samples.sampler_mask & (1U << i))) {
            cmd.u.draw.samples.sampler_mask |= (1U << i);
            cmd.u.draw.samples.samplers[i] = vertexSamples.samplers[i];
        }
    }
    NVDMTLTexture *primary = _colorTargets[0];
    if (primary) {
        cmd.u.draw.target = (nvd_cmd_clear_color_t){ .buffer = primary.linearBuffer.backendBuffer,
            .offset = primary.bufferOffset, .width = (uint32_t)primary.width,
            .height = (uint32_t)primary.height, .row_pitch = (uint32_t)primary.linearRowPitch,
            .pixel_format = (uint32_t)primary.pixelFormat };
    }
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
- (void)drawPrimitives:(MTLPrimitiveType)primitiveType
        indirectBuffer:(id<MTLBuffer>)indirectBuffer
  indirectBufferOffset:(NSUInteger)indirectBufferOffset
{
    if (_ended || _invalid) return;
    if (primitiveType > MTLPrimitiveTypeTriangleStrip ||
        ![indirectBuffer isKindOfClass:[NVDMTLBuffer class]] ||
        indirectBuffer.device != _renderCommand.device ||
        (indirectBufferOffset & 3U) != 0 ||
        indirectBufferOffset > indirectBuffer.length ||
        indirectBuffer.length - indirectBufferOffset < sizeof(MTLDrawPrimitivesIndirectArguments)) {
        [self rejectDraw]; return;
    }
    [_renderCommand retainResourceIfNeeded:indirectBuffer];
    const uint8_t *base = (const uint8_t *)indirectBuffer.contents;
    if (!base) {
        /* GPU-only private indirect buffer requires MME indirect path (wired post-merge). */
        [self rejectDraw]; return;
    }
    MTLDrawPrimitivesIndirectArguments args;
    memcpy(&args, base + indirectBufferOffset, sizeof(args));
    if (!args.vertexCount || !args.instanceCount)
        return; /* Metal spec: zero count indirect draw is a valid no-op. */
    [self encodeTriangles:primitiveType first:args.vertexStart count:args.vertexCount
                instances:args.instanceCount baseVertex:0 baseInstance:args.baseInstance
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
- (void)drawIndexedPrimitives:(MTLPrimitiveType)primitiveType
                    indexType:(MTLIndexType)indexType
                  indexBuffer:(id<MTLBuffer>)indexBuffer
            indexBufferOffset:(NSUInteger)indexBufferOffset
               indirectBuffer:(id<MTLBuffer>)indirectBuffer
         indirectBufferOffset:(NSUInteger)indirectBufferOffset
{
    if (_ended || _invalid) return;
    if (primitiveType > MTLPrimitiveTypeTriangleStrip ||
        (indexType != MTLIndexTypeUInt16 && indexType != MTLIndexTypeUInt32) ||
        ![indexBuffer isKindOfClass:[NVDMTLBuffer class]] || indexBuffer.device != _renderCommand.device ||
        ![indirectBuffer isKindOfClass:[NVDMTLBuffer class]] || indirectBuffer.device != _renderCommand.device ||
        (indirectBufferOffset & 3U) != 0 ||
        indirectBufferOffset > indirectBuffer.length ||
        indirectBuffer.length - indirectBufferOffset < sizeof(MTLDrawIndexedPrimitivesIndirectArguments)) {
        [self rejectDraw]; return;
    }
    NSUInteger indexBytes = indexType == MTLIndexTypeUInt16 ? 2 : 4;
    if ((indexBufferOffset % indexBytes) != 0 || indexBufferOffset > indexBuffer.length) {
        [self rejectDraw]; return;
    }
    [_renderCommand retainResourceIfNeeded:indirectBuffer];
    [_renderCommand retainResourceIfNeeded:indexBuffer];
    const uint8_t *base = (const uint8_t *)indirectBuffer.contents;
    if (!base) {
        [self rejectDraw]; return;
    }
    MTLDrawIndexedPrimitivesIndirectArguments args;
    memcpy(&args, base + indirectBufferOffset, sizeof(args));
    if (!args.indexCount || !args.instanceCount)
        return; /* Metal spec: zero count indirect draw is a valid no-op. */
    if ((NSUInteger)args.indexStart > (indexBuffer.length - indexBufferOffset) / indexBytes) {
        [self rejectDraw]; return;
    }
    NSUInteger effectiveOffset = indexBufferOffset + (NSUInteger)args.indexStart * indexBytes;
    [self encodeTriangles:primitiveType first:0 count:args.indexCount instances:args.instanceCount
               baseVertex:args.baseVertex baseInstance:args.baseInstance
              indexBuffer:indexBuffer offset:effectiveOffset indexBytes:indexBytes];
}
- (void)updateFence:(id<MTLFence>)fence afterStages:(MTLRenderStages)stages
{
    if (!stages) [self rejectDraw];
    else if (!_ended) [_renderCommand encodeFence:fence render:YES];
}

- (void)waitForFence:(id<MTLFence>)fence beforeStages:(MTLRenderStages)stages
{
    if (!stages) [self rejectDraw];
    else if (!_ended) [_renderCommand encodeFence:fence render:YES];
}

- (void)endEncoding {
    if (_ended) return;
    _ended = YES;
    [super endEncoding];
}
@end
