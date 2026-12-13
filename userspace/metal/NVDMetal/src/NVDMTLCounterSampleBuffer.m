/* SPDX-License-Identifier: MIT
 *
 * NVDMTLCounterSampleBuffer, NVDMTLCounterSet, NVDMTLCounter, monotonic
 * timestamps, command buffer diagnostics/logs, encoder counter hooks, and
 * NVDMTLParallelRenderCommandEncoder.
 *
 * Reference: Apple macOS 26.5 SDK Metal/MTLCounters.h, Metal/MTLCommandBuffer.h,
 * Metal/MTLFunctionLog.h, and Metal/MTLParallelRenderCommandEncoder.h.
 */

#import "NVDMTLMetal3.h"
#import <objc/runtime.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

/* --------------------------------------------------------------------------
 * Monotonic nanosecond timestamps & host-time correlation
 * -------------------------------------------------------------------------- */

static _Atomic(uint64_t) gNVDLastTimestampNS = 0;

uint64_t nvdMonotonicTimestampNS(void)
{
    uint64_t now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    if (now == 0)
        now = 1;
    uint64_t prev = atomic_load_explicit(&gNVDLastTimestampNS, memory_order_relaxed);
    while (1) {
        uint64_t next = (now >= prev) ? now : prev;
        if (atomic_compare_exchange_weak_explicit(&gNVDLastTimestampNS, &prev, next,
                                                  memory_order_relaxed, memory_order_relaxed)) {
            return next;
        }
    }
}

CFTimeInterval nvdHostTimeSeconds(void)
{
    return (CFTimeInterval)nvdMonotonicTimestampNS() / 1e9;
}

/* --------------------------------------------------------------------------
 * Encoder <-> CommandBuffer weak association
 * -------------------------------------------------------------------------- */

static const void *kNVDEncoderCmdBufKey = &kNVDEncoderCmdBufKey;

@interface NVDWeakCommandBufferBox : NSObject
@property (nonatomic, weak) NVDMTLCommandBuffer *commandBuffer;
@end

@implementation NVDWeakCommandBufferBox
@end

void nvdAssociateEncoderCommandBuffer(id encoder, NVDMTLCommandBuffer *commandBuffer)
{
    if (!encoder || !commandBuffer)
        return;
    NVDWeakCommandBufferBox *box = [[NVDWeakCommandBufferBox alloc] init];
    box.commandBuffer = commandBuffer;
    objc_setAssociatedObject(encoder, kNVDEncoderCmdBufKey, box, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
}

NVDMTLCommandBuffer * _Nullable nvdEncoderCommandBuffer(id encoder)
{
    if (!encoder)
        return nil;
    NVDWeakCommandBufferBox *box = objc_getAssociatedObject(encoder, kNVDEncoderCmdBufKey);
    if (box && box.commandBuffer)
        return box.commandBuffer;
    if ([encoder respondsToSelector:@selector(commandBuffer)]) {
        id cb = [encoder performSelector:@selector(commandBuffer)];
        if ([cb isKindOfClass:[NVDMTLCommandBuffer class]])
            return (NVDMTLCommandBuffer *)cb;
    }
    return nil;
}

/* --------------------------------------------------------------------------
 * Command Buffer Diagnostics: Encoder Info & Log Container
 * -------------------------------------------------------------------------- */

@implementation NVDMTLCommandBufferEncoderInfo {
    NSMutableArray<NSString *> *_signposts;
}

- (instancetype)initWithLabel:(nullable NSString *)label
{
    self = [super init];
    if (self) {
        _label = [label copy] ?: @"";
        _signposts = [NSMutableArray array];
        _errorState = MTLCommandEncoderErrorStateUnknown;
    }
    return self;
}

- (NSArray<NSString *> *)debugSignposts
{
    @synchronized (self) { return [_signposts copy]; }
}

- (void)setDebugSignposts:(NSArray<NSString *> *)debugSignposts
{
    @synchronized (self) {
        [_signposts setArray:debugSignposts ?: @[]];
    }
}

- (void)addDebugSignpost:(NSString *)signpost
{
    if (!signpost)
        return;
    @synchronized (self) {
        [_signposts addObject:[signpost copy]];
    }
}

@end

@implementation NVDMTLLogContainer {
    NSMutableArray<id<MTLFunctionLog>> *_logs;
}

- (instancetype)init
{
    return [self initWithLogs:nil];
}

- (instancetype)initWithLogs:(nullable NSArray<id<MTLFunctionLog>> *)logs
{
    self = [super init];
    if (self) {
        _logs = logs ? [logs mutableCopy] : [NSMutableArray array];
    }
    return self;
}

- (void)addLog:(id<MTLFunctionLog>)log
{
    if (!log)
        return;
    @synchronized (self) {
        [_logs addObject:log];
    }
}

- (NSUInteger)count
{
    @synchronized (self) { return _logs.count; }
}

- (NSUInteger)countByEnumeratingWithState:(NSFastEnumerationState *)state
                                  objects:(id __unsafe_unretained _Nullable [_Nonnull])buffer
                                    count:(NSUInteger)len
{
    return [_logs countByEnumeratingWithState:state objects:buffer count:len];
}

@end

/* --------------------------------------------------------------------------
 * MTLCounter & MTLCounterSet
 * -------------------------------------------------------------------------- */

@implementation NVDMTLCounter {
    NSString *_name;
}

- (instancetype)initWithName:(NSString *)name
{
    self = [super init];
    if (self) {
        _name = [name copy] ?: @"";
    }
    return self;
}

- (NSString *)name { return _name; }

@end

@implementation NVDMTLCounterSet {
    NSString *_name;
    NSArray<id<MTLCounter>> *_counters;
}

+ (instancetype)timestampCounterSet
{
    static NVDMTLCounterSet *shared = nil;
    static dispatch_once_t onceToken;
    dispatch_once(&onceToken, ^{
        NVDMTLCounter *ts = [[NVDMTLCounter alloc] initWithName:MTLCommonCounterTimestamp];
        shared = [[NVDMTLCounterSet alloc] initWithName:MTLCommonCounterSetTimestamp counters:@[ts]];
    });
    return shared;
}

- (instancetype)initWithName:(NSString *)name counters:(NSArray<id<MTLCounter>> *)counters
{
    self = [super init];
    if (self) {
        _name = [name copy] ?: @"";
        _counters = [counters copy] ?: @[];
    }
    return self;
}

- (NSString *)name { return _name; }
- (NSArray<id<MTLCounter>> *)counters { return _counters; }

@end

/* --------------------------------------------------------------------------
 * NVDMTLCounterSampleBuffer
 * -------------------------------------------------------------------------- */

static NSError *nvdMakeCounterError(MTLCounterSampleBufferError code, NSString *message)
{
    return [NSError errorWithDomain:MTLCounterErrorDomain
                               code:code
                           userInfo:@{ NSLocalizedDescriptionKey : message ?: @"Counter sample buffer error" }];
}

@implementation NVDMTLCounterSampleBuffer {
    NVDMTLDevice *_device;
    NSString *_label;
    NSUInteger _sampleCount;
    MTLStorageMode _storageMode;
    id<MTLCounterSet> _counterSet;
    uint64_t *_samples;
}

@synthesize storageMode = _storageMode;
@synthesize counterSet = _counterSet;

- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                             descriptor:(MTLCounterSampleBufferDescriptor *)descriptor
                                  error:(NSError *__autoreleasing _Nullable *)error
{
    if (!device || !descriptor) {
        if (error) *error = nvdMakeCounterError(MTLCounterSampleBufferErrorInvalid, @"Invalid counter sample buffer descriptor");
        return nil;
    }
    if (!descriptor.counterSet || ![descriptor.counterSet.name isEqualToString:MTLCommonCounterSetTimestamp]) {
        if (error) *error = nvdMakeCounterError(MTLCounterSampleBufferErrorInvalid, @"Unsupported or nil MTLCounterSet");
        return nil;
    }
    if (descriptor.sampleCount == 0 || descriptor.sampleCount > (16ULL * 1024 * 1024)) {
        if (error) *error = nvdMakeCounterError(MTLCounterSampleBufferErrorInvalid, @"Invalid sampleCount for MTLCounterSampleBuffer");
        return nil;
    }
    if (descriptor.storageMode != MTLStorageModeShared && descriptor.storageMode != MTLStorageModePrivate) {
        if (error) *error = nvdMakeCounterError(MTLCounterSampleBufferErrorInvalid,
                                                @"MTLCounterSampleBuffer storageMode must be Shared or Private");
        return nil;
    }

    uint64_t *buf = (uint64_t *)malloc(descriptor.sampleCount * sizeof(uint64_t));
    if (!buf) {
        if (error) *error = nvdMakeCounterError(MTLCounterSampleBufferErrorOutOfMemory, @"Out of memory allocating counter sample buffer");
        return nil;
    }
    /* Initialize unsampled entries to MTLCounterErrorValue per MTLCounters.h. */
    for (NSUInteger i = 0; i < descriptor.sampleCount; i++)
        buf[i] = MTLCounterErrorValue;

    self = [super init];
    if (!self) {
        free(buf);
        return nil;
    }
    _device = device;
    _label = [descriptor.label copy] ?: @"";
    _sampleCount = descriptor.sampleCount;
    _storageMode = descriptor.storageMode;
    _counterSet = descriptor.counterSet;
    _samples = buf;
    return self;
}

- (void)dealloc
{
    free(_samples);
    _samples = NULL;
}

- (id<MTLDevice>)device { return _device; }
- (NSString *)label { return _label; }
- (NSUInteger)sampleCount { return _sampleCount; }

- (BOOL)sampleTimestampAtIndex:(NSUInteger)sampleIndex
{
    if (sampleIndex >= _sampleCount)
        return NO;
    uint64_t ts = nvdMonotonicTimestampNS();
    @synchronized (self) {
        _samples[sampleIndex] = ts;
    }
    return YES;
}

- (nullable NSData *)resolveCounterRange:(NSRange)range
{
    /* Per MTLCounters.h: resolveCounterRange: is only valid for MTLStorageModeShared. */
    if (_storageMode != MTLStorageModeShared)
        return nil;
    if (range.location > _sampleCount || range.length > _sampleCount - range.location)
        return nil;
    if (range.length == 0)
        return [NSData data];

    size_t byteLen = range.length * sizeof(MTLCounterResultTimestamp);
    NSMutableData *out = [NSMutableData dataWithLength:byteLen];
    if (!out)
        return nil;
    MTLCounterResultTimestamp *dst = (MTLCounterResultTimestamp *)out.mutableBytes;
    @synchronized (self) {
        for (NSUInteger i = 0; i < range.length; i++) {
            dst[i].timestamp = _samples[range.location + i];
        }
    }
    return out;
}

- (BOOL)resolveRange:(NSRange)range
            toBuffer:(id<MTLBuffer>)destinationBuffer
              offset:(NSUInteger)destinationOffset
{
    if (!destinationBuffer || !destinationBuffer.contents || destinationBuffer.device != _device)
        return NO;
    if (range.location > _sampleCount || range.length > _sampleCount - range.location)
        return NO;
    size_t byteLen = range.length * sizeof(MTLCounterResultTimestamp);
    if (destinationOffset > destinationBuffer.length || byteLen > destinationBuffer.length - destinationOffset)
        return NO;
    if (byteLen == 0)
        return YES;

    MTLCounterResultTimestamp *dst = (MTLCounterResultTimestamp *)((uint8_t *)destinationBuffer.contents + destinationOffset);
    @synchronized (self) {
        for (NSUInteger i = 0; i < range.length; i++) {
            dst[i].timestamp = _samples[range.location + i];
        }
    }
    if (destinationBuffer.storageMode == MTLStorageModeManaged)
        [destinationBuffer didModifyRange:NSMakeRange(destinationOffset, byteLen)];
    return YES;
}

@end

/* --------------------------------------------------------------------------
 * Encoder categories for counter sampling & blit resolve
 * (avoids modifying NVDMTLEncoders.m)
 * -------------------------------------------------------------------------- */

static void nvdEnqueueCounterSample(id encoder,
                                    id<MTLDevice> device,
                                    id<MTLCounterSampleBuffer> sampleBuffer,
                                    NSUInteger sampleIndex)
{
    NVDMTLCommandBuffer *cb = nvdEncoderCommandBuffer(encoder);
    if (![sampleBuffer isKindOfClass:[NVDMTLCounterSampleBuffer class]] ||
        sampleBuffer.device != device ||
        sampleIndex >= sampleBuffer.sampleCount) {
        [cb rejectEncoding];
        return;
    }
    NVDMTLCounterSampleBuffer *csb = (NVDMTLCounterSampleBuffer *)sampleBuffer;
    [cb retainResourceIfNeeded:csb];
    if (cb) {
        [cb appendTransfer:^BOOL {
            return [csb sampleTimestampAtIndex:sampleIndex];
        }];
    } else {
        [csb sampleTimestampAtIndex:sampleIndex];
    }
}

#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wobjc-protocol-method-implementation"

@implementation NVDMTLRenderCommandEncoder (NVDMTLCounters)

- (void)sampleCountersInBuffer:(id<MTLCounterSampleBuffer>)sampleBuffer
                 atSampleIndex:(NSUInteger)sampleIndex
                   withBarrier:(BOOL)barrier
{
    (void)barrier;
    nvdEnqueueCounterSample(self, self.device, sampleBuffer, sampleIndex);
}

@end

@implementation NVDMTLComputeCommandEncoder (NVDMTLCounters)

- (void)sampleCountersInBuffer:(id<MTLCounterSampleBuffer>)sampleBuffer
                 atSampleIndex:(NSUInteger)sampleIndex
                   withBarrier:(BOOL)barrier
{
    (void)barrier;
    nvdEnqueueCounterSample(self, self.device, sampleBuffer, sampleIndex);
}

@end

@implementation NVDMTLBlitCommandEncoder (NVDMTLCounters)

- (void)sampleCountersInBuffer:(id<MTLCounterSampleBuffer>)sampleBuffer
                 atSampleIndex:(NSUInteger)sampleIndex
                   withBarrier:(BOOL)barrier
{
    (void)barrier;
    nvdEnqueueCounterSample(self, self.device, sampleBuffer, sampleIndex);
}

- (void)resolveCounters:(id<MTLCounterSampleBuffer>)sampleBuffer
                inRange:(NSRange)range
      destinationBuffer:(id<MTLBuffer>)destinationBuffer
      destinationOffset:(NSUInteger)destinationOffset
{
    NVDMTLCommandBuffer *cb = nvdEncoderCommandBuffer(self);
    if (![sampleBuffer isKindOfClass:[NVDMTLCounterSampleBuffer class]] ||
        sampleBuffer.device != self.device ||
        !destinationBuffer || destinationBuffer.device != self.device) {
        [cb rejectEncoding];
        return;
    }
    NVDMTLCounterSampleBuffer *csb = (NVDMTLCounterSampleBuffer *)sampleBuffer;
    if (range.location > csb.sampleCount || range.length > csb.sampleCount - range.location) {
        [cb rejectEncoding];
        return;
    }
    [cb retainResourceIfNeeded:csb];
    [cb retainResourceIfNeeded:destinationBuffer];
    if (cb) {
        [cb appendTransfer:^BOOL {
            return [csb resolveRange:range toBuffer:destinationBuffer offset:destinationOffset];
        }];
    } else {
        [csb resolveRange:range toBuffer:destinationBuffer offset:destinationOffset];
    }
}

@end

#pragma clang diagnostic pop

/* --------------------------------------------------------------------------
 * NVDMTLParallelRenderCommandEncoder
 * -------------------------------------------------------------------------- */

@implementation NVDMTLParallelRenderCommandEncoder {
    NVDMTLCommandBuffer *_parentCmdBuf;
    MTLRenderPassDescriptor *_descriptor;
    NSMutableArray<NVDMTLCommandBuffer *> *_subCommandBuffers;
    NSMutableDictionary<NSNumber *, NSNumber *> *_colorStoreOverrides;
    NVDMTLCommandBufferEncoderInfo *_encoderInfo;
    BOOL _ended;
}

- (nullable instancetype)initWithNVDCommandBuffer:(NVDMTLCommandBuffer *)commandBuffer
                                       descriptor:(MTLRenderPassDescriptor *)descriptor
{
    if (!commandBuffer || !descriptor)
        return nil;
    self = [super init];
    if (!self)
        return nil;
    _parentCmdBuf = commandBuffer;
    _descriptor = [descriptor copy];
    _subCommandBuffers = [NSMutableArray array];
    _colorStoreOverrides = [NSMutableDictionary dictionary];
    _encoderInfo = [[NVDMTLCommandBufferEncoderInfo alloc] initWithLabel:self.label];
    [_parentCmdBuf recordEncoderInfo:_encoderInfo];
    return self;
}

- (void)setLabel:(nullable NSString *)label
{
    [super setLabel:label];
    _encoderInfo.label = label ?: @"";
}

- (id<MTLDevice>)device
{
    return _parentCmdBuf.device;
}

- (void)insertDebugSignpost:(NSString *)string
{
    [_encoderInfo addDebugSignpost:string];
}

- (void)pushDebugGroup:(NSString *)string
{
    [_encoderInfo addDebugSignpost:string];
}

- (void)popDebugGroup
{
}

- (nullable id<MTLRenderCommandEncoder>)renderCommandEncoder
{
    @synchronized (self) {
        if (_ended)
            return nil;

        NVDMTLCommandBuffer *subBuf = [_parentCmdBuf createDeferredSubCommandBuffer];
        if (!subBuf)
            return nil;

        MTLRenderPassDescriptor *subDesc = [_descriptor copy];
        BOOL isFirst = (_subCommandBuffers.count == 0);

        for (NSUInteger i = 0; i < 8; i++) {
            MTLRenderPassColorAttachmentDescriptor *att = subDesc.colorAttachments[i];
            if (!att.texture)
                continue;
            if (!isFirst && att.loadAction == MTLLoadActionClear)
                att.loadAction = MTLLoadActionLoad;
            if (att.storeAction == MTLStoreActionUnknown)
                att.storeAction = MTLStoreActionStore;
        }
        if (subDesc.depthAttachment.texture) {
            if (!isFirst && subDesc.depthAttachment.loadAction == MTLLoadActionClear)
                subDesc.depthAttachment.loadAction = MTLLoadActionLoad;
            if (subDesc.depthAttachment.storeAction == MTLStoreActionUnknown)
                subDesc.depthAttachment.storeAction = MTLStoreActionStore;
        }
        if (subDesc.stencilAttachment.texture) {
            if (!isFirst && subDesc.stencilAttachment.loadAction == MTLLoadActionClear)
                subDesc.stencilAttachment.loadAction = MTLLoadActionLoad;
            if (subDesc.stencilAttachment.storeAction == MTLStoreActionUnknown)
                subDesc.stencilAttachment.storeAction = MTLStoreActionStore;
        }

        id<MTLRenderCommandEncoder> enc =
            [[NVDMTLRenderCommandEncoder alloc] initWithNVDCommandBuffer:subBuf descriptor:subDesc];
        if (!enc)
            return nil;
        nvdAssociateEncoderCommandBuffer(enc, subBuf);
        [_subCommandBuffers addObject:subBuf];
        return enc;
    }
}

- (void)setColorStoreAction:(MTLStoreAction)storeAction atIndex:(NSUInteger)colorAttachmentIndex
{
    if (colorAttachmentIndex >= 8)
        return;
    @synchronized (self) {
        _descriptor.colorAttachments[colorAttachmentIndex].storeAction = storeAction;
        _colorStoreOverrides[@(colorAttachmentIndex)] = @(storeAction);
    }
}

- (void)setDepthStoreAction:(MTLStoreAction)storeAction
{
    @synchronized (self) {
        _descriptor.depthAttachment.storeAction = storeAction;
    }
}

- (void)setStencilStoreAction:(MTLStoreAction)storeAction
{
    @synchronized (self) {
        _descriptor.stencilAttachment.storeAction = storeAction;
    }
}

- (void)setColorStoreActionOptions:(MTLStoreActionOptions)storeActionOptions atIndex:(NSUInteger)colorAttachmentIndex
{
    if (colorAttachmentIndex >= 8)
        return;
    @synchronized (self) {
        _descriptor.colorAttachments[colorAttachmentIndex].storeActionOptions = storeActionOptions;
    }
}

- (void)setDepthStoreActionOptions:(MTLStoreActionOptions)storeActionOptions
{
    @synchronized (self) {
        _descriptor.depthAttachment.storeActionOptions = storeActionOptions;
    }
}

- (void)setStencilStoreActionOptions:(MTLStoreActionOptions)storeActionOptions
{
    @synchronized (self) {
        _descriptor.stencilAttachment.storeActionOptions = storeActionOptions;
    }
}

- (void)endEncoding
{
    NSArray<NVDMTLCommandBuffer *> *subs = nil;
    NSDictionary<NSNumber *, NSNumber *> *overrides = nil;
    @synchronized (self) {
        if (_ended)
            return;
        /* If no sub-encoder was created, still materialize the render pass load/clear/store. */
        if (_subCommandBuffers.count == 0) {
            id<MTLRenderCommandEncoder> emptyEnc = [self renderCommandEncoder];
            [emptyEnc endEncoding];
        }
        _ended = YES;
        subs = [_subCommandBuffers copy];
        overrides = [_colorStoreOverrides copy];
    }

    for (NVDMTLCommandBuffer *sub in subs) {
        [_parentCmdBuf mergeDeferredSubCommandBuffer:sub];
    }
    for (NSNumber *idx in overrides) {
        [_parentCmdBuf overrideColorStoreAction:(MTLStoreAction)overrides[idx].unsignedIntegerValue
                                        atIndex:idx.unsignedIntegerValue];
    }
}

@end
