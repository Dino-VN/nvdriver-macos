/* SPDX-License-Identifier: MIT
 *
 * Internal declarations for Metal 3 / Metal 3.2 API surfaces in NVDMetal:
 *   - MTLArgumentEncoder (Tier 1 & Tier 2) + stable 64-bit gpuResourceID
 *   - MTLIndirectCommandBuffer + render/compute indirect commands
 *   - MTLIOCommandQueue / MTLIOCommandBuffer / MTLIOFileHandle (Fast Resource Loading)
 *   - MTLCounterSampleBuffer / MTLCounterSet / MTLCounter + GPU timestamps
 *   - MTLParallelRenderCommandEncoder + command buffer diagnostics/logs
 *   - MTLResidencySet (Metal 3.2 / macOS 15+)
 */

#ifndef NVD_MTL_METAL3_H
#define NVD_MTL_METAL3_H

#import "NVDMTLPrivate.h"

NS_ASSUME_NONNULL_BEGIN

/* --------------------------------------------------------------------------
 * Stable 64-bit GPU resource IDs (for Tier 2 argument buffers & bindless)
 * -------------------------------------------------------------------------- */

MTLResourceID nvdGetOrAssignResourceID(id _Nullable object);

/* --------------------------------------------------------------------------
 * Monotonic nanosecond timestamps & host-time correlation
 * -------------------------------------------------------------------------- */

uint64_t nvdMonotonicTimestampNS(void);
CFTimeInterval nvdHostTimeSeconds(void);

/* --------------------------------------------------------------------------
 * Encoder <-> CommandBuffer association & diagnostics tracking
 * (keeps NVDMTLEncoders.m untouched to avoid merge conflicts)
 * -------------------------------------------------------------------------- */

@interface NVDMTLCommandBufferEncoderInfo : NSObject <MTLCommandBufferEncoderInfo>
@property (nonatomic, strong) NSString *label;
@property (nonatomic, strong) NSArray<NSString *> *debugSignposts;
@property (nonatomic) MTLCommandEncoderErrorState errorState;
- (instancetype)initWithLabel:(nullable NSString *)label;
- (void)addDebugSignpost:(NSString *)signpost;
@end

@interface NVDMTLLogContainer : NSObject <MTLLogContainer>
- (instancetype)initWithLogs:(nullable NSArray<id<MTLFunctionLog>> *)logs;
- (void)addLog:(id<MTLFunctionLog>)log;
@property (nonatomic, readonly) NSUInteger count;
@end

void nvdAssociateEncoderCommandBuffer(id encoder, NVDMTLCommandBuffer *commandBuffer);
NVDMTLCommandBuffer * _Nullable nvdEncoderCommandBuffer(id encoder);

/* --------------------------------------------------------------------------
 * MTLArgumentEncoder (Tier 1 & Tier 2)
 * -------------------------------------------------------------------------- */

@interface NVDMTLIndirectArgumentBufferLayout : NSObject
@property (nonatomic, readonly, strong) MTLStructType *structType;
@property (nonatomic, readonly) NSUInteger encodedLength;
@property (nonatomic, readonly) NSUInteger alignment;
- (nullable instancetype)initWithStructType:(MTLStructType *)structType device:(NVDMTLDevice *)device;
@end

@interface NVDMTLArgumentEncoder : NSObject <MTLArgumentEncoder>
- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                              arguments:(NSArray<MTLArgumentDescriptor *> *)arguments;
- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                          bufferBinding:(id<MTLBufferBinding>)bufferBinding API_AVAILABLE(macos(13.0));
- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                             structType:(MTLStructType *)structType;
/* Register nested argument descriptor layout for a pointer argument index
 * (for callers creating nested encoders via newArgumentEncoderWithArguments:). */
- (void)setNestedArgumentDescriptors:(NSArray<MTLArgumentDescriptor *> *)descriptors
                       forBufferAtIndex:(NSUInteger)index;
@end

/* --------------------------------------------------------------------------
 * MTLIndirectCommandBuffer
 * -------------------------------------------------------------------------- */

@interface NVDMTLIndirectCommandBuffer : NVDMTLResource <MTLIndirectCommandBuffer>
@property (nonatomic, readonly) MTLIndirectCommandBufferDescriptor *icbDescriptor;
- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                             descriptor:(MTLIndirectCommandBufferDescriptor *)descriptor
                        maxCommandCount:(NSUInteger)maxCount
                                options:(MTLResourceOptions)options;
- (void)replayRenderCommandsInRange:(NSRange)range
                          onEncoder:(id<MTLRenderCommandEncoder>)encoder;
- (void)replayComputeCommandsInRange:(NSRange)range
                           onEncoder:(id<MTLComputeCommandEncoder>)encoder;
- (BOOL)copyRange:(NSRange)sourceRange
            toICB:(NVDMTLIndirectCommandBuffer *)destination
 destinationIndex:(NSUInteger)destinationIndex;
@end

/* --------------------------------------------------------------------------
 * Metal 3 Fast Resource Loading (MTLIOCommandQueue / Buffer / FileHandle)
 * -------------------------------------------------------------------------- */

@interface NVDMTLIOFileHandle : NSObject <MTLIOFileHandle>
@property (nonatomic, readonly) NSURL *url;
@property (nonatomic, readonly) BOOL isCompressed;
@property (nonatomic, readonly) MTLIOCompressionMethod compressionMethod;
- (nullable instancetype)initWithURL:(NSURL *)url
                               error:(NSError *__autoreleasing _Nullable *)error;
- (nullable instancetype)initWithURL:(NSURL *)url
                   compressionMethod:(MTLIOCompressionMethod)compressionMethod
                               error:(NSError *__autoreleasing _Nullable *)error;
- (BOOL)readBytes:(void *)destination
             size:(NSUInteger)size
           offset:(NSUInteger)offset
            error:(NSError *__autoreleasing _Nullable *)error;
@end

@interface NVDMTLIOCommandQueue : NSObject <MTLIOCommandQueue>
@property (nonatomic, readonly, strong) NVDMTLDevice *nvdDevice;
@property (nonatomic, readonly) MTLIOCommandQueueType type;
@property (nonatomic, readonly) MTLIOPriority priority;
@property (nonatomic, readonly) NSUInteger maxCommandBufferCount;
@property (nonatomic, readonly) NSUInteger maxCommandsInFlight;
@property (nonatomic, readonly, nullable) id<MTLIOScratchBufferAllocator> scratchBufferAllocator;
- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                             descriptor:(MTLIOCommandQueueDescriptor *)descriptor
                                  error:(NSError *__autoreleasing _Nullable *)error;
@end

@interface NVDMTLIOCommandBuffer : NSObject <MTLIOCommandBuffer>
- (nullable instancetype)initWithQueue:(NVDMTLIOCommandQueue *)queue
                    retainedReferences:(BOOL)retainedReferences;
@end

/* --------------------------------------------------------------------------
 * MTLCounterSampleBuffer & Counter Sets
 * -------------------------------------------------------------------------- */

@interface NVDMTLCounter : NSObject <MTLCounter>
- (instancetype)initWithName:(NSString *)name;
@end

@interface NVDMTLCounterSet : NSObject <MTLCounterSet>
+ (instancetype)timestampCounterSet;
- (instancetype)initWithName:(NSString *)name counters:(NSArray<id<MTLCounter>> *)counters;
@end

@interface NVDMTLCounterSampleBuffer : NSObject <MTLCounterSampleBuffer>
@property (nonatomic, readonly) MTLStorageMode storageMode;
@property (nonatomic, readonly) id<MTLCounterSet> counterSet;
- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                             descriptor:(MTLCounterSampleBufferDescriptor *)descriptor
                                  error:(NSError *__autoreleasing _Nullable *)error;
- (BOOL)sampleTimestampAtIndex:(NSUInteger)sampleIndex;
- (BOOL)resolveRange:(NSRange)range
            toBuffer:(id<MTLBuffer>)destinationBuffer
              offset:(NSUInteger)destinationOffset;
@end

/* --------------------------------------------------------------------------
 * MTLParallelRenderCommandEncoder
 * -------------------------------------------------------------------------- */

@interface NVDMTLParallelRenderCommandEncoder : _MTLObjectWithLabel <MTLParallelRenderCommandEncoder>
- (nullable instancetype)initWithNVDCommandBuffer:(NVDMTLCommandBuffer *)commandBuffer
                                       descriptor:(MTLRenderPassDescriptor *)descriptor;
@end

/* --------------------------------------------------------------------------
 * MTLResidencySet (Metal 3.2 / macOS 15+)
 * -------------------------------------------------------------------------- */

API_AVAILABLE(macos(15.0))
@interface NVDMTLResidencySet : NSObject <MTLResidencySet>
@property (nonatomic, readonly) BOOL isResident;
- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                             descriptor:(MTLResidencySetDescriptor *)descriptor
                                  error:(NSError *__autoreleasing _Nullable *)error;
- (NSArray<id<MTLAllocation>> *)committedAllocationsSnapshot;
@end

/* --------------------------------------------------------------------------
 * Internal command-buffer extension hooks (implemented in NVDMTLCommandQueue.m)
 * -------------------------------------------------------------------------- */

@interface NVDMTLCommandBuffer (NVDMTLMetal3Internal)
- (nullable instancetype)initWithNVDQueue:(NVDMTLCommandQueue *)queue
                               descriptor:(nullable MTLCommandBufferDescriptor *)descriptor;
- (nullable NVDMTLCommandBuffer *)createDeferredSubCommandBuffer;
- (void)mergeDeferredSubCommandBuffer:(NVDMTLCommandBuffer *)subBuffer;
- (void)overrideColorStoreAction:(MTLStoreAction)storeAction atIndex:(NSUInteger)index;
- (void)recordEncoderInfo:(NVDMTLCommandBufferEncoderInfo *)info;
@end

NS_ASSUME_NONNULL_END

#endif /* NVD_MTL_METAL3_H */
