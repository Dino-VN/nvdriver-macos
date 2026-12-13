/* SPDX-License-Identifier: MIT
 *
 * Minimal declarations for Metal.framework's exported _MTL* base classes
 * (verified against Metal.tbd and docs/METAL-PLUGIN-ABI.md on macOS 26.7.3)
 * and internal interfaces for NVDMetal plugin classes.
 */

#ifndef NVD_MTL_PRIVATE_H
#define NVD_MTL_PRIVATE_H

#import <Foundation/Foundation.h>
#import <IOKit/IOKitLib.h>
#import <Metal/Metal.h>

#include "nvd_metal_backend.h"

NS_ASSUME_NONNULL_BEGIN

/* --------------------------------------------------------------------------
 * Apple Metal.framework exported abstract base classes (Option A in
 * docs/METAL-PLUGIN-ABI.md). No superclass ivars are accessed directly.
 * -------------------------------------------------------------------------- */

@interface _MTLObjectWithLabel : NSObject
@property (nullable, copy) NSString *label;
@end

@interface _MTLDevice : NSObject <MTLDevice>
- (nullable instancetype)init;
- (nullable instancetype)initWithAcceleratorPort:(io_service_t)port;
@end

@interface _MTLCommandQueue : _MTLObjectWithLabel <MTLCommandQueue>
- (nullable instancetype)initWithDevice:(id<MTLDevice>)device;
- (nullable instancetype)initWithDevice:(id<MTLDevice>)device
                   maxCommandBufferCount:(NSUInteger)maxCommandBufferCount;
- (nullable instancetype)initWithDevice:(id<MTLDevice>)device
                             descriptor:(MTLCommandQueueDescriptor *)descriptor;
@end

@interface _MTLCommandBuffer : _MTLObjectWithLabel <MTLCommandBuffer>
- (nullable instancetype)initWithQueue:(id<MTLCommandQueue>)queue
                    retainedReferences:(BOOL)retainedReferences;
@end

@interface _MTLCommandEncoder : _MTLObjectWithLabel <MTLCommandEncoder>
- (nullable instancetype)initWithCommandBuffer:(id<MTLCommandBuffer>)commandBuffer;
- (void)endEncoding;
@end

@interface _MTLResource : _MTLObjectWithLabel <MTLResource>
@end

@interface _MTLComputePipelineState : NSObject <MTLComputePipelineState>
- (nullable instancetype)initWithDevice:(id<MTLDevice>)device
                pipelineStateDescriptor:(MTLComputePipelineDescriptor *)descriptor;
@end
@interface _MTLRenderPipelineState : NSObject <MTLRenderPipelineState>
@end

@interface _MTLLibrary : _MTLObjectWithLabel <MTLLibrary>
@end

@interface _MTLFunction : _MTLObjectWithLabel <MTLFunction>
- (nullable NSData *)bitcodeData;
@end

/* --------------------------------------------------------------------------
 * NVDMetal plugin classes
 * -------------------------------------------------------------------------- */

@class NVDMTLCommandQueue;
@class NVDMTLCommandBuffer;
@class NVDMTLBuffer;
@class NVDMTLTexture;
@class NVDMTLLibrary;
@class NVDMTLFunction;
@class NVDMTLFunctionHandle;
@class NVDMTLVisibleFunctionTable;
@class NVDMTLDynamicLibrary;
@class NVDMTLComputePipelineState;
@class NVDMTLRenderPipelineState;
@class NVDMTLBinaryArchive;
@interface NVDHeapRange : NSObject
@property (nonatomic) NSRange span;
@end

// The device owns the backend. Its queues retain both the device and the
// channel, so retiring a channel cannot invalidate an in-flight submission.
@interface NVDMTLSubmissionChannel : NSObject
@property (nonatomic, readonly) nvd_queue_t *backendQueue;
- (nullable instancetype)initWithBackend:(nvd_backend_t *)backend;
@end

@interface NVDMTLDevice : _MTLDevice <MTLDevice>
@property (nonatomic, readonly) nvd_backend_t *backend;
// Keep this reference out of autorelease pools that may outlive the backend.
- (nullable NVDMTLSubmissionChannel *)acquireSubmissionChannel NS_RETURNS_RETAINED;
- (void)retireSubmissionChannel:(NVDMTLSubmissionChannel *)channel;

/* Standard Metal.framework entry point (docs/METAL-PLUGIN-ABI.md §1.1). */
- (nullable instancetype)initWithAcceleratorPort:(io_service_t)port;

/* Offline / host-test entry points: attach a caller-owned or newly created
 * mock or RMAPI-mock backend without touching IOKit. */
- (nullable instancetype)initWithBackend:(nvd_backend_t *)backend
                            ownsBackend:(BOOL)ownsBackend;
+ (nullable instancetype)newOfflineMockDevice;
+ (nullable instancetype)newOfflineRmapiDevice;

/* Helper for creating an offline stub/SPIR-V/AIR library in tests. */
- (NVDMTLLibrary *)newOfflineLibraryWithFunctions:(NSDictionary<NSString *, NSData *> *)functions
                                           irKind:(nvd_shader_ir_kind_t)irKind;

- (nullable id<MTLBinaryArchive>)newBinaryArchiveWithDescriptor:(MTLBinaryArchiveDescriptor *)descriptor
                                                        options:(NSUInteger)options
                                                          error:(NSError *_Nullable *_Nullable)error;
- (MTLLanguageVersion)maxLanguageVersion;
@end

@interface NVDMTLBinaryArchive : NSObject <MTLBinaryArchive>
- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                             descriptor:(MTLBinaryArchiveDescriptor *)descriptor
                                options:(NSUInteger)options
                                  error:(NSError *_Nullable *_Nullable)error;
@property (nonatomic, readonly) NSUInteger options;
- (BOOL)lookupPrecompiledForFunction:(id<MTLFunction>)function
                     linkedFunctions:(nullable MTLLinkedFunctions *)linkedFunctions
                               stage:(uint32_t)stage
                             outSass:(NSData * _Nullable * _Nonnull)outSass
                      outPrecompiled:(nvd_shader_precompiled_t *)outPrecompiled;
- (BOOL)hasStitchedLibraryForDescriptor:(MTLStitchedLibraryDescriptor *)descriptor;
@end

@interface NVDMTLHeap : NSObject <MTLHeap>
- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device descriptor:(MTLHeapDescriptor *)descriptor;
- (void)releaseRange:(NVDHeapRange *)range;
+ (MTLSizeAndAlign)bufferLayout:(NSUInteger)length options:(MTLResourceOptions)options limit:(NSUInteger)limit;
+ (MTLSizeAndAlign)textureLayout:(MTLTextureDescriptor *)descriptor limit:(NSUInteger)limit;
@end

@interface NVDMTLEvent : NSObject <MTLEvent>
- (instancetype)initWithDevice:(nullable id<MTLDevice>)device;
- (void)signal:(uint64_t)value;
- (BOOL)deferUntil:(uint64_t)value resume:(dispatch_block_t)resume;
@end

@interface NVDMTLSharedEvent : NVDMTLEvent <MTLSharedEvent>
+ (nullable instancetype)fromHandle:(MTLSharedEventHandle *)handle;
@end

@interface NVDMTLFence : NSObject <MTLFence>
- (instancetype)initWithDevice:(id<MTLDevice>)device;
@end

@interface NVDMTLCommandQueue : _MTLCommandQueue <MTLCommandQueue>
@property (nonatomic, readonly, strong) NVDMTLDevice *nvdDevice;
- (int)submitCommands:(const nvd_cmd_t * _Nullable)commands count:(size_t)count;
- (void)setCompletionQueue:(nullable dispatch_queue_t)queue;
- (nullable dispatch_queue_t)nvdCompletionQueue;
- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device
                     maxCommandBufferCount:(NSUInteger)maxCount;
@end

@interface NVDMTLDepthStencilState : NSObject <MTLDepthStencilState>
@property (nonatomic, readonly) BOOL depthWriteEnabled;
@property (nonatomic, readonly) MTLCompareFunction depthCompareFunction;
@property (nonatomic, readonly, nullable) MTLStencilDescriptor *frontFaceStencil;
@property (nonatomic, readonly, nullable) MTLStencilDescriptor *backFaceStencil;
- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                            descriptor:(MTLDepthStencilDescriptor *)descriptor;
@end

@interface NVDMTLCommandBuffer : _MTLCommandBuffer <MTLCommandBuffer>
@property (nonatomic, readonly, strong) NVDMTLCommandQueue *nvdQueue;
- (nullable instancetype)initWithNVDQueue:(NVDMTLCommandQueue *)queue
                       retainedReferences:(BOOL)retainedReferences;
- (void)rejectEncoding;
- (void)rejectRenderPass:(NSString *)reason;
- (void)appendTransfer:(BOOL (^)(void))transfer;
- (void)encodeFence:(id<MTLFence>)fence render:(BOOL)render;
- (void)appendCommand:(const nvd_cmd_t *)cmd;
- (void)retainResourceIfNeeded:(id)object;
- (nullable id<MTLBuffer>)copyInlineBytes:(const void *)bytes length:(NSUInteger)length;
- (BOOL)useIOSurfaceRenderTarget:(NVDMTLTexture *)texture loadAction:(MTLLoadAction)loadAction
                    storeAction:(MTLStoreAction)storeAction;
- (BOOL)useIOSurfaceSampleTexture:(NVDMTLTexture *)texture;
@end

@interface NVDMTLComputeCommandEncoder : _MTLCommandEncoder <MTLComputeCommandEncoder>
- (nullable instancetype)initWithNVDCommandBuffer:(NVDMTLCommandBuffer *)commandBuffer;
@end

@interface NVDMTLBlitCommandEncoder : _MTLCommandEncoder <MTLBlitCommandEncoder>
- (nullable instancetype)initWithNVDCommandBuffer:(NVDMTLCommandBuffer *)commandBuffer;
@end

@interface NVDMTLRenderCommandEncoder : _MTLCommandEncoder <MTLRenderCommandEncoder>
- (nullable instancetype)initWithNVDCommandBuffer:(NVDMTLCommandBuffer *)commandBuffer
                                      descriptor:(MTLRenderPassDescriptor *)descriptor;
@end

@interface NVDMTLRenderPipelineState : _MTLRenderPipelineState <MTLRenderPipelineState>
@property (nonatomic, readonly) nvd_shader_t *vertexShader;
@property (nonatomic, readonly) nvd_shader_t *fragmentShader;
@property (nonatomic, readonly) MTLPixelFormat pixelFormat;
@property (nonatomic, readonly) MTLPixelFormat depthAttachmentPixelFormat;
@property (nonatomic, readonly) MTLPixelFormat stencilAttachmentPixelFormat;
@property (nonatomic, readonly) BOOL premultipliedAlpha;
@property (nonatomic, readonly) nvd_vertex_layout_t vertexLayout;
@property (nonatomic, readonly, nullable) MTLRenderPipelineReflection *reflection;
- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                             descriptor:(MTLRenderPipelineDescriptor *)descriptor
                                  error:(NSError *__autoreleasing _Nullable *)error;
- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                             descriptor:(MTLRenderPipelineDescriptor *)descriptor
                                options:(MTLPipelineOption)options
                             reflection:(MTLAutoreleasedRenderPipelineReflection *_Nullable)reflection
                                  error:(NSError *__autoreleasing _Nullable *)error;
@end

@interface NVDMTLSamplerState : NSObject <MTLSamplerState>
@property (nonatomic, readonly) nvd_sampler_desc_t sampler;
- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device descriptor:(MTLSamplerDescriptor *)descriptor;
@end

// SkyLight MetalBacking::ApplyAnnotationData on 25G342 sets this PID before
// the inherited label. MTLResourceSPI encodings are v20@0:8i16 and i16@0:8.
@interface NVDMTLResource : _MTLResource
@property (atomic) pid_t responsibleProcess;
@end

@interface NVDMTLBuffer : NVDMTLResource <MTLBuffer>
@property (nonatomic, readonly) nvd_buffer_t *backendBuffer;
@property (nonatomic, readonly, nullable) IOSurfaceRef importedSurface;
- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device importingSurface:(IOSurfaceRef)surface;
- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device
                                    length:(NSUInteger)length
                                   options:(MTLResourceOptions)options
                              initialBytes:(nullable const void *)bytes;
- (nullable instancetype)initWithHeap:(NVDMTLHeap *)heap
                             backing:(NVDMTLBuffer *)backing
                              length:(NSUInteger)length
                               range:(NVDHeapRange *)range;
@end

@interface NVDMTLTexture : NVDMTLResource <MTLTexture>
- (nullable instancetype)initWithHeapBuffer:(NVDMTLBuffer *)buffer
                                descriptor:(MTLTextureDescriptor *)descriptor
                               bytesPerRow:(NSUInteger)pitch;
@property (nonatomic, readonly) nvd_texture_t *backendTexture;
@property (nonatomic, readonly) BOOL nilLayoutValid;
@property (nonatomic, readonly) uint64_t nilSizeBytes;
@property (nonatomic, readonly) uint32_t nilAlignBytes;
@property (nonatomic, readonly) uint16_t nilTileMode;
@property (nonatomic, readonly) uint32_t nilGobHeight;
@property (nonatomic, readonly) uint8_t nilGobType;
- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device
                                descriptor:(MTLTextureDescriptor *)descriptor;
- (nullable instancetype)initWithBuffer:(NVDMTLBuffer *)buffer
                              descriptor:(MTLTextureDescriptor *)descriptor
                                  offset:(NSUInteger)offset bytesPerRow:(NSUInteger)bytesPerRow;
@property (nonatomic, readonly, nullable) NVDMTLBuffer *linearBuffer;
@property (nonatomic, readonly) NSUInteger bufferOffset;
@property (nonatomic, readonly) NSUInteger bufferBytesPerRow;
@property (nonatomic, readonly) NSUInteger linearRowPitch;
@property (nonatomic, readonly, nullable) IOSurfaceRef iosurface;
@property (nonatomic, readonly) NSUInteger iosurfacePlane;
- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device
                                descriptor:(MTLTextureDescriptor *)descriptor
                                 iosurface:(IOSurfaceRef)surface
                                     plane:(NSUInteger)plane;
@property (nonatomic, readonly) NSUInteger sliceCount;
@property (nonatomic, readonly) NSUInteger texelBytes;
- (MTLSize)sizeAtLevel:(NSUInteger)level;
- (BOOL)validRegion:(MTLRegion)region level:(NSUInteger)level slice:(NSUInteger)slice;
- (BOOL)transfer:(MTLRegion)region level:(NSUInteger)level slice:(NSUInteger)slice
           bytes:(void *)bytes row:(NSUInteger)row image:(NSUInteger)image upload:(BOOL)upload;
- (nullable void *)iosurfaceBaseAddress;
- (void)storeToLockedIOSurface;
- (BOOL)loadFromIOSurface;
- (BOOL)prepareLockedIOSurfaceSource;
@end

@interface NVDMTLFunction : _MTLFunction <MTLFunction>
@property (nonatomic, readonly) nvd_shader_ir_kind_t irKind;
@property (nonatomic, readonly, copy) NSString *symbolName;
@property (nonatomic, readonly, nullable, copy) MTLFunctionConstantValues *constantValues;
@property (nonatomic, readonly, nullable, copy) NSArray<id<MTLFunction>> *stitchedDependencies;
- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device
                                      name:(NSString *)name
                              functionType:(MTLFunctionType)functionType
                               bitcodeData:(nullable NSData *)bitcodeData
                                    irKind:(nvd_shader_ir_kind_t)irKind;
- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device
                                      name:(NSString *)name
                                symbolName:(nullable NSString *)symbolName
                              functionType:(MTLFunctionType)functionType
                               bitcodeData:(nullable NSData *)bitcodeData
                                    irKind:(nvd_shader_ir_kind_t)irKind
                            constantValues:(nullable MTLFunctionConstantValues *)constantValues
                      stitchedDependencies:(nullable NSArray<id<MTLFunction>> *)dependencies;
@end

@interface NVDMTLLibrary : _MTLLibrary <MTLLibrary>
@property (nonatomic, readonly, copy) NSDictionary<NSString *, NSData *> *functionBitcodeMap;
- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device
                                 functions:(NSDictionary<NSString *, NSData *> *)functions
                                    irKind:(nvd_shader_ir_kind_t)irKind;
- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device
                        stitchedFunctions:(NSDictionary<NSString *, NVDMTLFunction *> *)stitchedFunctions;
@end

@interface NVDMTLFunctionHandle : NSObject <MTLFunctionHandle>
@property (nonatomic, readonly) uint64_t functionId;
@property (nonatomic, readonly, strong) id<MTLFunction> function;
- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                               function:(id<MTLFunction>)function
                             functionId:(uint64_t)functionId;
@end

@interface NVDMTLVisibleFunctionTable : NVDMTLResource <MTLVisibleFunctionTable>
@property (nonatomic, readonly) NSUInteger functionCount;
@property (nonatomic, readonly, strong) NVDMTLBuffer *backingBuffer;
- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                             descriptor:(MTLVisibleFunctionTableDescriptor *)descriptor;
- (uint64_t)functionIdAtIndex:(NSUInteger)index;
@end

@interface NVDMTLDynamicLibrary : NSObject <MTLDynamicLibrary>
@property (nonatomic, readonly, nullable, strong) id<MTLLibrary> sourceLibrary;
@property (nonatomic, readonly, nullable, copy) NSData *serializedData;
- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                                library:(id<MTLLibrary>)library
                                  error:(NSError *__autoreleasing _Nullable *)error;
- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                                    url:(NSURL *)url
                                  error:(NSError *__autoreleasing _Nullable *)error;
@end

@interface NVDMTLComputePipelineState : _MTLComputePipelineState <MTLComputePipelineState>
@property (nonatomic, readonly) nvd_shader_t *backendShader;
@property (nonatomic, readonly, nullable) NSData *sassData;
@property (nonatomic, readonly) NSUInteger sassSize;
@property (nonatomic, readonly) uint32_t gprCount;
@property (nonatomic, readonly) uint32_t instructionCount;
@property (nonatomic, readonly) uint32_t barrierCount;
@property (nonatomic, readonly) uint32_t bufferBindingMask;
@property (nonatomic, readonly) uint32_t scratchBytes;
@property (nonatomic, readonly) uint32_t smVersion;
@property (nonatomic, readonly, nullable) MTLComputePipelineReflection *reflection;
- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device
                             backendShader:(nvd_shader_t *)shader
                                shaderInfo:(const nvd_shader_info_t *)info
                                     label:(nullable NSString *)label;
- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device
                             backendShader:(nvd_shader_t *)shader
                                shaderInfo:(const nvd_shader_info_t *)info
                                     label:(nullable NSString *)label
                                descriptor:(nullable MTLComputePipelineDescriptor *)descriptor
                                reflection:(nullable MTLComputePipelineReflection *)reflection;
@end

/* Pipeline helper entry points implemented in NVDMTLPipeline.m. */
NSData *_Nullable nvdExtractFunctionBitcode(id<MTLFunction> fn);
NSString *_Nullable nvdFunctionSymbolName(id<MTLFunction> fn);
NSArray<NSData *> *nvdExtractFunctionConstantEntries(id<MTLFunction> fn,
                                                     uint32_t *_Nullable outIndices,
                                                     size_t maxEntries,
                                                     size_t *_Nullable outCount);
id<MTLComputePipelineState> _Nullable nvdCompileComputePipeline(
    NVDMTLDevice *device,
    MTLComputePipelineDescriptor *descriptor,
    MTLPipelineOption options,
    MTLAutoreleasedComputePipelineReflection *_Nullable reflection,
    NSError *__autoreleasing _Nullable *error);
id<MTLLibrary> _Nullable nvdBuildStitchedLibrary(
    NVDMTLDevice *device,
    MTLStitchedLibraryDescriptor *descriptor,
    NSError *__autoreleasing _Nullable *error);

NS_ASSUME_NONNULL_END

#endif /* NVD_MTL_PRIVATE_H */
