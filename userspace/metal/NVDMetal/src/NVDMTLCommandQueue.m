/* SPDX-License-Identifier: MIT
 *
 * NVDMTLCommandQueue & NVDMTLCommandBuffer.
 */

#import "NVDMTLPrivate.h"
#import "NVDMTLMetal3.h"
#import <IOSurface/IOSurface.h>
#import <os/log.h>
#include "nvd_rmapi_backend.h"

#include <stdlib.h>
#include <stdatomic.h>
#include <string.h>

// MTLEvent.h defines a monotonic timeline. The same condition protects
// registration and signaling, so reaching a threshold cannot lose a waiter.
@interface NVDNotification : NSObject
@property uint64_t threshold;
@property (copy) void (^deliver)(uint64_t);
@end
@implementation NVDNotification
@end

@implementation NVDMTLEvent {
    NSCondition *_condition;
    uint64_t _value;
    NSMutableArray<NVDNotification *> *_pending;
}
@synthesize device = _device, label = _label;

- (instancetype)initWithDevice:(id<MTLDevice>)device
{
    if ((self = [super init])) {
        _device = device;
        _condition = [NSCondition new];
        _pending = [NSMutableArray array];
    }
    return self;
}

- (uint64_t)currentValue
{
    [_condition lock];
    uint64_t value = _value;
    [_condition unlock];
    return value;
}

- (BOOL)registerThreshold:(uint64_t)value delivery:(void (^)(uint64_t))delivery
{
    [_condition lock];
    BOOL deferred = _value < value;
    if (deferred) {
        NVDNotification *notification = [NVDNotification new];
        notification.threshold = value;
        notification.deliver = delivery;
        [_pending addObject:notification];
    }
    [_condition unlock];
    return deferred;
}

- (BOOL)deferUntil:(uint64_t)value resume:(dispatch_block_t)resume
{
    return [self registerThreshold:value delivery:^(uint64_t reached) {
        (void)reached;
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), resume);
    }];
}

- (void)signal:(uint64_t)value
{
    [_condition lock];
    if (value > _value) {
        _value = value;
        // Delivery only enqueues blocks. Never call client code on this lock.
        NSIndexSet *ready = [_pending indexesOfObjectsPassingTest:
            ^BOOL(NVDNotification *n, NSUInteger index, BOOL *stop) {
                (void)index; (void)stop;
                if (value < n.threshold) return NO;
                n.deliver(value);
                return YES;
            }];
        [_pending removeObjectsAtIndexes:ready];
        [_condition broadcast];
    }
    [_condition unlock];
}

- (BOOL)waitForValue:(uint64_t)value timeout:(uint64_t)ms
{
    NSDate *end = [NSDate dateWithTimeIntervalSinceNow:ms / 1000.0];
    [_condition lock];
    while (_value < value && ms && [_condition waitUntilDate:end]) {}
    BOOL reached = _value >= value;
    [_condition unlock];
    return reached;
}
@end

// Process-local handles retain the timeline independently of the exporting
// device. No access to MTLSharedEventHandle's private representation.
@interface NVDSharedEventHandle : MTLSharedEventHandle
@property (strong) NVDMTLSharedEvent *event;
@end
@implementation NVDSharedEventHandle
- (NSString *)label { return _event.label; }
- (instancetype)initWithCoder:(NSCoder *)coder
{
    (void)coder;
    return nil;
}
- (void)encodeWithCoder:(NSCoder *)coder
{
    [coder failWithError:[NSError errorWithDomain:NSCocoaErrorDomain code:NSCoderInvalidValueError
        userInfo:@{NSLocalizedDescriptionKey: @"NVDMetal shared events require the exporting process"}]];
}
@end

@implementation NVDMTLSharedEvent
- (uint64_t)signaledValue { return self.currentValue; }
- (void)setSignaledValue:(uint64_t)value { [self signal:value]; }

- (BOOL)waitUntilSignaledValue:(uint64_t)value timeoutMS:(uint64_t)milliseconds
{
    return [self waitForValue:value timeout:milliseconds];
}

- (void)notifyListener:(MTLSharedEventListener *)listener atValue:(uint64_t)value
                 block:(MTLSharedEventNotificationBlock)block
{
    dispatch_queue_t queue = listener.dispatchQueue;
    if (!queue || !block) return;
    __weak NVDMTLSharedEvent *weakEvent = self;
    void (^deliver)(uint64_t) = ^(uint64_t reached) {
        NVDMTLSharedEvent *event = weakEvent;
        dispatch_async(queue, ^{ block(event, reached); });
    };
    if (![self registerThreshold:value delivery:deliver]) deliver(self.currentValue);
}

- (MTLSharedEventHandle *)newSharedEventHandle
{
    NVDSharedEventHandle *handle = [NVDSharedEventHandle new];
    handle.event = self;
    return handle;
}

+ (instancetype)fromHandle:(MTLSharedEventHandle *)handle
{
    return [handle isKindOfClass:NVDSharedEventHandle.class] ? ((NVDSharedEventHandle *)handle).event : nil;
}
@end

@implementation NVDMTLFence
@synthesize device = _device, label = _label;
- (instancetype)initWithDevice:(id<MTLDevice>)device
{
    if ((self = [super init])) _device = device;
    return self;
}
@end

@implementation NVDMTLSubmissionChannel {
    nvd_backend_t *_backend;
}

- (nullable instancetype)initWithBackend:(nvd_backend_t *)backend
{
    self = [super init];
    if (!self) return nil;
    _backend = backend;
    // Use the backend default. Each _MTLCommandQueue keeps its own limit.
    _backendQueue = backend->ops->queue_create(backend, 0);
    if (!_backendQueue) {
        os_log_error(OS_LOG_DEFAULT, "NVDMetal: channel creation failed: %{public}s",
                     nvd_rmapi_backend_last_error());
        return nil;
    }
    return self;
}

- (void)dealloc
{
    if (_backendQueue)
        _backend->ops->queue_destroy(_backend, _backendQueue);
}
@end

#pragma mark - NVDMTLCommandQueue

@interface NVDMTLCommandBuffer ()
- (BOOL)executeUntilWait;
@end

@implementation NVDMTLCommandQueue {
    NSMutableArray<NVDMTLCommandBuffer *> *_pending;
    NVDMTLDevice *_nvdDevice;
    NVDMTLSubmissionChannel *_channel;
    dispatch_queue_t _completionQueue;
    NSMutableSet<id<MTLResidencySet>> *_residencySets;
}

@synthesize nvdDevice = _nvdDevice;

- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device
                     maxCommandBufferCount:(NSUInteger)maxCount
{
    if (!device)
        return nil;
    self = [super initWithDevice:device maxCommandBufferCount:maxCount ? maxCount : 64];
    if (!self)
        return nil;

    _pending = [NSMutableArray array];
    _residencySets = [NSMutableSet set];
    _nvdDevice = device;
    _channel = [device acquireSubmissionChannel];
    if (!_channel)
        return nil;
    return self;
}

// An unsatisfied event suspends only this logical queue. No backend,
// IOSurface or queue lock survives the wait.
- (void)drain
{
    for (;;) {
        NVDMTLCommandBuffer *head;
        @synchronized (_pending) { head = _pending.firstObject; }
        if (![head executeUntilWait]) return;
        @synchronized (_pending) {
            [_pending removeObjectAtIndex:0];
            if (!_pending.count) return;
        }
    }
}

- (void)submitBuffer:(NVDMTLCommandBuffer *)buffer
{
    @synchronized (_pending) {
        [_pending addObject:buffer];
        if (_pending.count > 1) return;
    }
    [self drain];
}

- (void)dealloc
{
    // Drop a retired channel while the device still owns its backend.
    _channel = nil;
}

- (id<MTLDevice>)device
{
    return _nvdDevice;
}

- (int)submitCommands:(const nvd_cmd_t *)commands count:(size_t)count
{
    nvd_backend_t *backend = _nvdDevice.backend;
    int rc = backend->ops->submit(backend, _channel.backendQueue, commands, count);
    if (rc == NVD_RMAPI_ERROR_TIMEOUT || rc == NVD_RMAPI_ERROR_QUEUE_FAILED)
        [_nvdDevice retireSubmissionChannel:_channel];
    return rc;
}

// MTLIOAccelCommandQueue SPI on 25G342: v24@0:8@16. SkyLight sets a
// completion queue in CompositorMetal::new_compositor before submitting work.
- (void)setCompletionQueue:(nullable dispatch_queue_t)queue
{
    @synchronized (self) { _completionQueue = queue; }
}

- (nullable dispatch_queue_t)nvdCompletionQueue
{
    @synchronized (self) { return _completionQueue; }
}

// Metal 487.4.4 MTLIOAccelCommandQueue SPI has c24@0:8Q16 for these
// priority setters. CoreImage::CIMetalCommandQueueCreate and RenderBox call
// them during queue creation. Return NO because the RM queue currently
// exposes no priority update. Command submission remains available.
// Fixed queue priority for the synchronous RM backend. Both getter ABIs are
// Q16@0:8 on MTLIOAccelCommandQueue. The setters below reject changes.
- (NSUInteger)getGPUPriority
{
    return 0;
}

- (NSUInteger)getBackgroundGPUPriority
{
    return 0;
}

- (BOOL)setBackgroundGPUPriority:(NSUInteger)priority
{
    (void)priority;
    return NO;
}

- (BOOL)setGPUPriority:(NSUInteger)priority
{
    (void)priority;
    return NO;
}

- (nullable id<MTLCommandBuffer>)commandBuffer
{
    return [[NVDMTLCommandBuffer alloc] initWithNVDQueue:self retainedReferences:YES];
}

- (nullable id<MTLCommandBuffer>)commandBufferWithUnretainedReferences
{
    return [[NVDMTLCommandBuffer alloc] initWithNVDQueue:self retainedReferences:NO];
}

- (nullable id<MTLCommandBuffer>)commandBufferWithDescriptor:(MTLCommandBufferDescriptor *)descriptor
{
    return [[NVDMTLCommandBuffer alloc] initWithNVDQueue:self descriptor:descriptor];
}

- (void)addResidencySet:(id<MTLResidencySet>)residencySet
{
    if (!residencySet)
        return;
    @synchronized (_residencySets) {
        [_residencySets addObject:residencySet];
    }
}

- (void)addResidencySets:(const id<MTLResidencySet> _Nonnull[_Nonnull])residencySets
                   count:(NSUInteger)count
{
    if (!residencySets || count == 0)
        return;
    @synchronized (_residencySets) {
        for (NSUInteger i = 0; i < count; i++) {
            if (residencySets[i])
                [_residencySets addObject:residencySets[i]];
        }
    }
}

- (void)removeResidencySet:(id<MTLResidencySet>)residencySet
{
    if (!residencySet)
        return;
    @synchronized (_residencySets) {
        [_residencySets removeObject:residencySet];
    }
}

- (void)removeResidencySets:(const id<MTLResidencySet> _Nonnull[_Nonnull])residencySets
                      count:(NSUInteger)count
{
    if (!residencySets || count == 0)
        return;
    @synchronized (_residencySets) {
        for (NSUInteger i = 0; i < count; i++) {
            if (residencySets[i])
                [_residencySets removeObject:residencySets[i]];
        }
    }
}

- (NSArray<id<MTLResidencySet>> *)residencySetsSnapshot
{
    @synchronized (_residencySets) {
        return [_residencySets allObjects];
    }
}

@end

#pragma mark - NVDMTLCommandBuffer

// One staging allocation per output. The first pass determines whether to
// import pixels, and the last determines whether to publish the result.
@interface NVDOutputSurface : NSObject
@property(nonatomic, strong) NVDMTLTexture *texture;
@property(nonatomic) BOOL load, store;
@end
@implementation NVDOutputSurface
@end

// A boundary follows a contiguous range of backend commands. Snapshot the
// surface set with that range so a signal sees published pixels and a wait
// precedes import of the next range's sources.
@interface NVDBoundary : NSObject
@property size_t end;
@property (strong) NVDMTLEvent *event;
@property uint64_t value;
@property BOOL wait;
@property (copy) BOOL (^transfer)(void);
@property (strong) NSMutableDictionary<NSNumber *, NVDOutputSurface *> *targets;
@property (strong) NSMutableArray<NVDMTLTexture *> *sources;
@end
@implementation NVDBoundary
@end

@implementation NVDMTLCommandBuffer {
    NSMutableArray<NVDBoundary *> *_boundaries;
    size_t _cursor, _nextBoundary;
    dispatch_group_t _scheduled, _completed;
    BOOL _scheduledLeft, _completedLeft;
    NVDMTLCommandQueue *_nvdQueue;
    BOOL _retained;
    NSMutableArray *_retainedObjects;
    NSMutableArray<MTLCommandBufferHandler> *_scheduledHandlers;
    NSMutableArray<MTLCommandBufferHandler> *_completedHandlers;
    NSMutableArray<dispatch_block_t> *_presentations;
    nvd_cmd_t *_cmds;
    size_t _cmdCount;
    size_t _cmdCapacity;
    // Completion queues can observe status concurrently with the synchronous
    // submitter. Atomic status publication also exposes the terminal error.
    _Atomic(MTLCommandBufferStatus) _nvdStatus;
    NSError *_nvdError;
    NSMutableDictionary<NSNumber *, NVDOutputSurface *> *_iosurfaceTargets;
    NSMutableArray<NVDMTLTexture *> *_iosurfaceSources;
    BOOL _encodeFailed;
    NSString *_renderPassFailure;
    MTLCommandBufferErrorOption _errorOptions;
    id<MTLLogState> _logState;
    NVDMTLLogContainer *_logs;
    NSMutableArray<NVDMTLCommandBufferEncoderInfo *> *_encoderInfos;
    NSMutableSet<id<MTLResidencySet>> *_residencySets;
    CFTimeInterval _kernelStartTime;
    CFTimeInterval _kernelEndTime;
    CFTimeInterval _gpuStartTime;
    CFTimeInterval _gpuEndTime;
}

@synthesize nvdQueue = _nvdQueue;

- (nullable instancetype)initWithNVDQueue:(NVDMTLCommandQueue *)queue
                       retainedReferences:(BOOL)retainedReferences
{
    MTLCommandBufferDescriptor *desc = [[MTLCommandBufferDescriptor alloc] init];
    desc.retainedReferences = retainedReferences;
    return [self initWithNVDQueue:queue descriptor:desc];
}

- (nullable instancetype)initWithNVDQueue:(NVDMTLCommandQueue *)queue
                               descriptor:(nullable MTLCommandBufferDescriptor *)descriptor
{
    if (!queue)
        return nil;
    BOOL retainedReferences = descriptor ? descriptor.retainedReferences : YES;
    self = [super initWithQueue:queue retainedReferences:retainedReferences];
    if (!self)
        return nil;

    _scheduled = dispatch_group_create();
    _completed = dispatch_group_create();
    dispatch_group_enter(_scheduled);
    dispatch_group_enter(_completed);
    _nvdQueue = queue;
    _retained = retainedReferences;
    _retainedObjects = retainedReferences ? [NSMutableArray array] : nil;
    _scheduledHandlers = [NSMutableArray array];
    _completedHandlers = [NSMutableArray array];
    _nvdStatus = MTLCommandBufferStatusNotEnqueued;
    _errorOptions = descriptor ? descriptor.errorOptions : MTLCommandBufferErrorOptionNone;
    if (@available(macOS 15.0, *)) {
        _logState = descriptor ? descriptor.logState : nil;
    }
    _logs = [[NVDMTLLogContainer alloc] init];
    _encoderInfos = [NSMutableArray array];
    _residencySets = [NSMutableSet set];
    return self;
}

- (void)dealloc
{
    if (_scheduled && !_scheduledLeft) {
        _scheduledLeft = YES;
        dispatch_group_leave(_scheduled);
    }
    if (_completed && !_completedLeft) {
        _completedLeft = YES;
        dispatch_group_leave(_completed);
    }
    free(_cmds);
    _cmds = NULL;
}

- (id<MTLDevice>)device
{
    return _nvdQueue.nvdDevice;
}

- (id<MTLCommandQueue>)commandQueue
{
    return _nvdQueue;
}

- (BOOL)retainedReferences
{
    return _retained;
}

- (MTLCommandBufferStatus)status
{
    return _nvdStatus;
}

- (nullable NSError *)error
{
    return _nvdError;
}

- (MTLCommandBufferErrorOption)errorOptions
{
    return _errorOptions;
}

- (id<MTLLogContainer>)logs
{
    return _logs;
}

- (CFTimeInterval)kernelStartTime { return _kernelStartTime; }
- (CFTimeInterval)kernelEndTime { return _kernelEndTime; }
- (CFTimeInterval)GPUStartTime { return _gpuStartTime; }
- (CFTimeInterval)GPUEndTime { return _gpuEndTime; }

- (void)useResidencySet:(id<MTLResidencySet>)residencySet
{
    if (!residencySet)
        return;
    @synchronized (_residencySets) {
        [_residencySets addObject:residencySet];
    }
    [self retainResourceIfNeeded:residencySet];
}

- (void)useResidencySets:(const id<MTLResidencySet> _Nonnull[_Nonnull])residencySets
                   count:(NSUInteger)count
{
    if (!residencySets || count == 0)
        return;
    @synchronized (_residencySets) {
        for (NSUInteger i = 0; i < count; i++) {
            if (residencySets[i]) {
                [_residencySets addObject:residencySets[i]];
                [self retainResourceIfNeeded:residencySets[i]];
            }
        }
    }
}

- (void)recordEncoderInfo:(NVDMTLCommandBufferEncoderInfo *)info
{
    if (!info)
        return;
    @synchronized (_encoderInfos) {
        [_encoderInfos addObject:info];
    }
}

- (nullable NVDMTLCommandBuffer *)createDeferredSubCommandBuffer
{
    MTLCommandBufferDescriptor *desc = [[MTLCommandBufferDescriptor alloc] init];
    desc.retainedReferences = _retained;
    desc.errorOptions = _errorOptions;
    return [[NVDMTLCommandBuffer alloc] initWithNVDQueue:_nvdQueue descriptor:desc];
}

- (void)mergeDeferredSubCommandBuffer:(NVDMTLCommandBuffer *)subBuffer
{
    if (!subBuffer)
        return;
    if (subBuffer->_encodeFailed) {
        if (subBuffer->_renderPassFailure && !_renderPassFailure)
            _renderPassFailure = [subBuffer->_renderPassFailure copy];
        _encodeFailed = YES;
    }
    if (subBuffer->_retainedObjects.count) {
        if (!_retainedObjects) _retainedObjects = [NSMutableArray array];
        [_retainedObjects addObjectsFromArray:subBuffer->_retainedObjects];
    }
    size_t baseOffset = _cmdCount;
    for (size_t i = 0; i < subBuffer->_cmdCount; i++) {
        [self appendCommand:&subBuffer->_cmds[i]];
    }
    if (subBuffer->_iosurfaceTargets.count) {
        if (!_iosurfaceTargets) _iosurfaceTargets = [NSMutableDictionary dictionary];
        for (NSNumber *key in subBuffer->_iosurfaceTargets) {
            NVDOutputSurface *src = subBuffer->_iosurfaceTargets[key];
            NVDOutputSurface *existing = _iosurfaceTargets[key];
            if (!existing) {
                _iosurfaceTargets[key] = src;
            } else {
                existing.store = src.store;
            }
        }
    }
    if (subBuffer->_iosurfaceSources.count) {
        if (!_iosurfaceSources) _iosurfaceSources = [NSMutableArray array];
        for (NVDMTLTexture *tex in subBuffer->_iosurfaceSources) {
            if ([_iosurfaceSources indexOfObjectIdenticalTo:tex] == NSNotFound)
                [_iosurfaceSources addObject:tex];
        }
    }
    for (NVDBoundary *b in subBuffer->_boundaries) {
        if (!_boundaries) _boundaries = [NSMutableArray array];
        b.end += baseOffset;
        [_boundaries addObject:b];
    }
    @synchronized (_encoderInfos) {
        [_encoderInfos addObjectsFromArray:subBuffer->_encoderInfos];
    }
}

- (void)overrideColorStoreAction:(MTLStoreAction)storeAction atIndex:(NSUInteger)index
{
    (void)index;
    BOOL shouldStore = (storeAction == MTLStoreActionStore ||
                        storeAction == MTLStoreActionStoreAndMultisampleResolve);
    for (NVDOutputSurface *surf in _iosurfaceTargets.allValues) {
        surf.store = shouldStore;
    }
}

// QuartzCore CA::OGL::MetalContext::start_command_buffer queries
// MTLCommandBufferSPI protectionOptions (0 = unprotected).
- (NSUInteger)protectionOptions { return 0; }
- (void)setProtectionOptions:(NSUInteger)options { (void)options; }
- (void)addPurgedResource:(id)resource { (void)resource; }
- (void)addPurgedHeap:(id)heap { (void)heap; }

- (void)retainResourceIfNeeded:(id)object
{
    if (_retained && object) {
        [_retainedObjects addObject:object];
    }
}

// MTLRenderCommandEncoder.h and MTLComputeCommandEncoder.h require
// set*Bytes to copy the data. The client never owns the temporary buffer,
// including when commandBufferWithUnretainedReferences was used.
- (nullable id<MTLBuffer>)copyInlineBytes:(const void *)bytes length:(NSUInteger)length
{
    id<MTLBuffer> buffer = nil;
    if (bytes && length && length <= 4096)
        buffer = [self.device newBufferWithBytes:bytes length:length options:MTLResourceStorageModeShared];
    if (!buffer) {
        _encodeFailed = YES;
    } else if (!_retained) {
        if (!_retainedObjects) _retainedObjects = [NSMutableArray array];
        [_retainedObjects addObject:buffer];
    }
    return buffer;
}

- (void)appendCommand:(const nvd_cmd_t *)cmd
{
    if (!cmd)
        return;
    if (_cmdCount == _cmdCapacity) {
        size_t newCap = _cmdCapacity ? _cmdCapacity * 2 : 16;
        nvd_cmd_t *grown = realloc(_cmds, newCap * sizeof(*_cmds));
        if (!grown) {
            _encodeFailed = YES;
            return;
        }
        _cmds = grown;
        _cmdCapacity = newCap;
    }
    _cmds[_cmdCount++] = *cmd;
}

- (NVDBoundary *)appendBoundary
{
    if (!_boundaries) _boundaries = [NSMutableArray array];
    NVDBoundary *boundary = [NVDBoundary new];
    boundary.end = _cmdCount;
    boundary.targets = _iosurfaceTargets;
    boundary.sources = _iosurfaceSources;
    _iosurfaceTargets = nil;
    _iosurfaceSources = nil;
    [_boundaries addObject:boundary];
    return boundary;
}

- (void)appendTransfer:(BOOL (^)(void))transfer
{
    [self appendBoundary].transfer = transfer;
}

- (void)encodeEvent:(id<MTLEvent>)event value:(uint64_t)value wait:(BOOL)wait
{
    if (![event isKindOfClass:NVDMTLEvent.class] || (event.device && event.device != self.device)) {
        [self rejectEncoding];
        return;
    }
    NVDBoundary *boundary = [self appendBoundary];
    boundary.event = (NVDMTLEvent *)event;
    boundary.value = value;
    boundary.wait = wait;
}

- (void)encodeSignalEvent:(id<MTLEvent>)event value:(uint64_t)value
{ [self encodeEvent:event value:value wait:NO]; }
- (void)encodeWaitForEvent:(id<MTLEvent>)event value:(uint64_t)value
{ [self encodeEvent:event value:value wait:YES]; }

// MTLFence is scoped to ordered encoder work. The single synchronous
// channel can conservatively flush all stages on both sides of the fence.
- (void)encodeFence:(id<MTLFence>)fence render:(BOOL)render
{
    if (![fence isKindOfClass:NVDMTLFence.class] || fence.device != self.device) {
        [self rejectEncoding];
        return;
    }
    [self retainResourceIfNeeded:fence];
    nvd_cmd_t cmd = {.type = NVD_CMD_MEMORY_BARRIER};
    cmd.u.barrier.scope = MTLBarrierScopeBuffers | MTLBarrierScopeTextures | MTLBarrierScopeRenderTargets;
    cmd.u.barrier.render = render;
    [self appendCommand:&cmd];
    // DMA, compute and graphics have distinct engines. Finish the entire
    // preceding batch, including DMA, before submitting the next one.
    [self appendBoundary];
}

- (void)rejectEncoding
{
    _encodeFailed = YES;
}

- (void)rejectRenderPass:(NSString *)reason
{
    if (!_renderPassFailure) _renderPassFailure = [reason copy];
    [self rejectEncoding];
}

- (BOOL)useIOSurfaceRenderTarget:(NVDMTLTexture *)texture loadAction:(MTLLoadAction)loadAction
                      storeAction:(MTLStoreAction)storeAction
{
    IOSurfaceID surfaceID = IOSurfaceGetID(texture.iosurface);
    for (NVDMTLTexture *source in _iosurfaceSources) {
        if (IOSurfaceGetID(source.iosurface) == surfaceID) {
            _encodeFailed = YES;
            return NO;
        }
    }
    if (!_iosurfaceTargets) _iosurfaceTargets = [NSMutableDictionary dictionary];
    NVDOutputSurface *target = _iosurfaceTargets[@(surfaceID)];
    if (!target) {
        target = [NVDOutputSurface new];
        target.texture = texture;
        target.load = loadAction == MTLLoadActionLoad;
        _iosurfaceTargets[@(surfaceID)] = target;
    } else if (target.texture != texture) {
        // Distinct wrappers have separate staging buffers. A later load
        // would read stale pixels from the other wrapper.
        _encodeFailed = YES;
        return NO;
    }
    target.store = storeAction == MTLStoreActionStore;
    return YES;
}

- (BOOL)useIOSurfaceSampleTexture:(NVDMTLTexture *)texture
{
    // Neither staged nor direct views see intermediate output before the fence.
    if (!texture.iosurface || _iosurfaceTargets[@(IOSurfaceGetID(texture.iosurface))]) {
        _encodeFailed = YES;
        return NO;
    }
    if (!_iosurfaceSources)
        _iosurfaceSources = [NSMutableArray array];
    if ([_iosurfaceSources indexOfObjectIdenticalTo:texture] == NSNotFound)
        [_iosurfaceSources addObject:texture];
    return YES;
}

- (BOOL)storeIOSurfaceTargets
{
    // Acquire all write locks in stable ID order before copying any output.
    // A failed acquisition must not publish a partial frame.
    NSArray<NSNumber *> *ids = [_iosurfaceTargets.allKeys sortedArrayUsingSelector:@selector(compare:)];
    NSMutableArray<NVDMTLTexture *> *locked = [NSMutableArray array];
    BOOL ok = YES;
    for (NSNumber *key in ids) {
        NVDOutputSurface *target = _iosurfaceTargets[key];
        if (!target.store) continue;
        NVDMTLTexture *texture = target.texture;
        if (!texture.linearBuffer.contents || texture.linearBuffer.importedSurface ||
            IOSurfaceLock(texture.iosurface, 0, NULL) != KERN_SUCCESS) {
            ok = NO;
            break;
        }
        [locked addObject:texture];
        if (!texture.iosurfaceBaseAddress) {
            ok = NO;
            break;
        }
    }
    if (ok) {
        for (NVDMTLTexture *texture in locked)
            [texture storeToLockedIOSurface];
    }
    for (NVDMTLTexture *texture in locked.reverseObjectEnumerator) {
        if (IOSurfaceUnlock(texture.iosurface, 0, NULL) != KERN_SUCCESS)
            ok = NO;
    }
    return ok;
}

- (void)addScheduledHandler:(MTLCommandBufferHandler)block
{
    if (block)
        [_scheduledHandlers addObject:[block copy]];
}

- (void)addCompletedHandler:(MTLCommandBufferHandler)block
{
    if (block)
        [_completedHandlers addObject:[block copy]];
}

- (void)addPresentation:(dispatch_block_t)presentation
{
    if (_nvdStatus >= MTLCommandBufferStatusCommitted)
        return;
    if (!_presentations)
        _presentations = [NSMutableArray array];
    [_presentations addObject:[presentation copy]];
}

- (void)presentDrawable:(id<MTLDrawable>)drawable
{
    [self addPresentation:^{ [drawable present]; }];
}

- (void)presentDrawable:(id<MTLDrawable>)drawable atTime:(CFTimeInterval)time
{
    [self addPresentation:^{ [drawable presentAtTime:time]; }];
}

- (void)presentDrawable:(id<MTLDrawable>)drawable afterMinimumDuration:(CFTimeInterval)duration
{
    [self addPresentation:^{ [drawable presentAfterMinimumDuration:duration]; }];
}

- (void)samplePassAttachment:(nullable id<MTLCounterSampleBuffer>)sampleBuffer
                       index:(NSUInteger)sampleIndex
{
    if (!sampleBuffer || sampleIndex == MTLCounterDontSample)
        return;
    if (![sampleBuffer isKindOfClass:[NVDMTLCounterSampleBuffer class]] ||
        sampleBuffer.device != self.device ||
        sampleIndex >= sampleBuffer.sampleCount) {
        [self rejectEncoding];
        return;
    }
    NVDMTLCounterSampleBuffer *csb = (NVDMTLCounterSampleBuffer *)sampleBuffer;
    [self retainResourceIfNeeded:csb];
    [self appendTransfer:^BOOL {
        return [csb sampleTimestampAtIndex:sampleIndex];
    }];
}

- (nullable id<MTLBlitCommandEncoder>)blitCommandEncoder
{
    NVDMTLBlitCommandEncoder *enc = [[NVDMTLBlitCommandEncoder alloc] initWithNVDCommandBuffer:self];
    if (enc) {
        nvdAssociateEncoderCommandBuffer(enc, self);
        [self recordEncoderInfo:[[NVDMTLCommandBufferEncoderInfo alloc] initWithLabel:@"Blit"]];
    }
    return enc;
}

- (nullable id<MTLBlitCommandEncoder>)blitCommandEncoderWithDescriptor:(MTLBlitPassDescriptor *)blitPassDescriptor
{
    if (blitPassDescriptor) {
        for (NSUInteger i = 0; i < 4; i++) {
            MTLBlitPassSampleBufferAttachmentDescriptor *att = blitPassDescriptor.sampleBufferAttachments[i];
            if (att && att.sampleBuffer) {
                [self samplePassAttachment:att.sampleBuffer index:att.startOfEncoderSampleIndex];
                [self samplePassAttachment:att.sampleBuffer index:att.endOfEncoderSampleIndex];
            }
        }
    }
    return [self blitCommandEncoder];
}

- (nullable id<MTLComputeCommandEncoder>)computeCommandEncoder
{
    NVDMTLComputeCommandEncoder *enc = [[NVDMTLComputeCommandEncoder alloc] initWithNVDCommandBuffer:self];
    if (enc) {
        nvdAssociateEncoderCommandBuffer(enc, self);
        [self recordEncoderInfo:[[NVDMTLCommandBufferEncoderInfo alloc] initWithLabel:@"Compute"]];
    }
    return enc;
}

- (nullable id<MTLRenderCommandEncoder>)renderCommandEncoderWithDescriptor:(MTLRenderPassDescriptor *)descriptor
{
    if (descriptor) {
        for (NSUInteger i = 0; i < 4; i++) {
            MTLRenderPassSampleBufferAttachmentDescriptor *att = descriptor.sampleBufferAttachments[i];
            if (att && att.sampleBuffer) {
                [self samplePassAttachment:att.sampleBuffer index:att.startOfVertexSampleIndex];
                [self samplePassAttachment:att.sampleBuffer index:att.endOfVertexSampleIndex];
                [self samplePassAttachment:att.sampleBuffer index:att.startOfFragmentSampleIndex];
                [self samplePassAttachment:att.sampleBuffer index:att.endOfFragmentSampleIndex];
            }
        }
    }
    NVDMTLRenderCommandEncoder *enc = [[NVDMTLRenderCommandEncoder alloc] initWithNVDCommandBuffer:self descriptor:descriptor];
    if (enc) {
        nvdAssociateEncoderCommandBuffer(enc, self);
        [self recordEncoderInfo:[[NVDMTLCommandBufferEncoderInfo alloc] initWithLabel:@"Render"]];
    }
    return enc;
}

- (nullable id<MTLParallelRenderCommandEncoder>)parallelRenderCommandEncoderWithDescriptor:(MTLRenderPassDescriptor *)renderPassDescriptor
{
    return [[NVDMTLParallelRenderCommandEncoder alloc] initWithNVDCommandBuffer:self descriptor:renderPassDescriptor];
}

- (nullable id<MTLComputeCommandEncoder>)computeCommandEncoderWithDispatchType:(MTLDispatchType)dispatchType
{
    (void)dispatchType;
    return [self computeCommandEncoder];
}

- (nullable id<MTLComputeCommandEncoder>)computeCommandEncoderWithDescriptor:(MTLComputePassDescriptor *)computePassDescriptor
{
    if (computePassDescriptor) {
        for (NSUInteger i = 0; i < 4; i++) {
            MTLComputePassSampleBufferAttachmentDescriptor *att = computePassDescriptor.sampleBufferAttachments[i];
            if (att && att.sampleBuffer) {
                [self samplePassAttachment:att.sampleBuffer index:att.startOfEncoderSampleIndex];
                [self samplePassAttachment:att.sampleBuffer index:att.endOfEncoderSampleIndex];
            }
        }
    }
    return [self computeCommandEncoder];
}

- (void)enqueue
{
    if (_nvdStatus == MTLCommandBufferStatusNotEnqueued) {
        _nvdStatus = MTLCommandBufferStatusEnqueued;
    }
}

- (void)dispatchHandlers:(NSMutableArray<MTLCommandBufferHandler> *)pending
{
    NSArray<MTLCommandBufferHandler> *handlers = [pending copy];
    [pending removeAllObjects];
    if (!handlers.count) return;
    dispatch_queue_t completionQueue = [_nvdQueue nvdCompletionQueue];
    dispatch_block_t callbacks = ^{
        for (MTLCommandBufferHandler handler in handlers) handler(self);
    };
    if (completionQueue) dispatch_async(completionQueue, callbacks);
    else callbacks();
}

- (void)commit
{
    if (_nvdStatus >= MTLCommandBufferStatusCommitted)
        return;
    if (_nvdStatus == MTLCommandBufferStatusNotEnqueued) {
        _nvdStatus = MTLCommandBufferStatusEnqueued;
    }
    _nvdStatus = MTLCommandBufferStatusCommitted;
    _kernelStartTime = nvdHostTimeSeconds();
    if (!_boundaries || _boundaries.lastObject.end < _cmdCount || _iosurfaceTargets || _iosurfaceSources)
        [self appendBoundary];
    [_nvdQueue submitBuffer:self];
}

// MTLCommandBufferSPI on 25G342, c16@0:8. RenderBox +0xe1961 falls
// back to waitUntilScheduled on NO. An earlier event wait can leave this
// buffer queued even after commit returns.
- (BOOL)commitAndWaitUntilSubmitted
{
    [self commit];
    MTLCommandBufferStatus status = self.status;
    return status == MTLCommandBufferStatusScheduled || status == MTLCommandBufferStatusCompleted;
}

// MTLCommandBufferSPI @16@0:8. RenderBox +0x69002 checks the returned
// encoder for dumpTexture:name:. This backend has no texture dump stream.
- (nullable id<MTLCommandEncoder>)debugCommandEncoder
{
    return nil;
}

- (BOOL)executeUntilWait
{
    if (_nvdStatus == MTLCommandBufferStatusCommitted) {
        _kernelEndTime = nvdHostTimeSeconds();
        if (_kernelEndTime < _kernelStartTime) _kernelEndTime = _kernelStartTime;
        _gpuStartTime = nvdHostTimeSeconds();
        if (_gpuStartTime < _kernelStartTime) _gpuStartTime = _kernelStartTime;
        _nvdStatus = MTLCommandBufferStatusScheduled;
        if (!_scheduledLeft) {
            _scheduledLeft = YES;
            dispatch_group_leave(_scheduled);
        }
        [self dispatchHandlers:_scheduledHandlers];
    }

    /* Keep queue + command-buffer residency sets alive across execution. */
    NSArray<id<MTLResidencySet>> *queueResidency = [_nvdQueue residencySetsSnapshot];
    (void)queueResidency;

    int rc = _encodeFailed ? NVD_RMAPI_ERROR_INVALID_COMMAND : 0;
    BOOL loadFailed = NO, storeFailed = NO, unlockFailed = NO;
    while (!rc && _nextBoundary < _boundaries.count) {
        NVDBoundary *step = _boundaries[_nextBoundary++];
        _iosurfaceTargets = step.targets;
        _iosurfaceSources = step.sources;
        // Protect staging from refresh through fence and store across all
        // queues on this device. A single lock avoids opposite lock orders
        // when two batches exchange source and destination.
        @synchronized ((_iosurfaceTargets.count || _iosurfaceSources.count) ? _nvdQueue.nvdDevice : nil) {
            for (NVDOutputSurface *target in _iosurfaceTargets.allValues) {
                if (target.load && ![target.texture loadFromIOSurface]) {
                    loadFailed = YES;
                    break;
                }
            }
            // Acquire each source once in stable ID order. Aliased staged
            // and direct views must see the same producer update. Unlock in
            // reverse order even on a partial acquisition or failed submit.
            [_iosurfaceSources sortUsingComparator:^NSComparisonResult(NVDMTLTexture *a, NVDMTLTexture *b) {
                IOSurfaceID x = IOSurfaceGetID(a.iosurface), y = IOSurfaceGetID(b.iosurface);
                return x < y ? NSOrderedAscending : x > y ? NSOrderedDescending : NSOrderedSame;
            }];
            NSMutableArray<NVDMTLTexture *> *locked = _iosurfaceSources.count ? [NSMutableArray array] : nil;
            if (!loadFailed) {
                for (NVDMTLTexture *source in _iosurfaceSources) {
                    IOSurfaceRef surface = source.iosurface;
                    if (!locked.count || IOSurfaceGetID(locked.lastObject.iosurface) != IOSurfaceGetID(surface)) {
                        if (IOSurfaceLock(surface, kIOSurfaceLockReadOnly, NULL) != KERN_SUCCESS) {
                            loadFailed = YES;
                            break;
                        }
                        [locked addObject:source];
                    }
                    if (![source prepareLockedIOSurfaceSource]) {
                        loadFailed = YES;
                        break;
                    }
                }
            }
            if (loadFailed) rc = NVD_RMAPI_ERROR_INVALID_COMMAND;
            else if (step.end > _cursor || (!_cmdCount && !step.event && !step.transfer))
                rc = [_nvdQueue submitCommands:_cmds ? _cmds + _cursor : NULL count:step.end - _cursor];
            for (NVDMTLTexture *source in locked.reverseObjectEnumerator) {
                if (IOSurfaceUnlock(source.iosurface, kIOSurfaceLockReadOnly, NULL) != KERN_SUCCESS)
                    unlockFailed = YES;
            }
            if (rc == 0 && !unlockFailed && _iosurfaceTargets.count)
                storeFailed = ![self storeIOSurfaceTargets];
        }
        if (rc || unlockFailed || storeFailed) break;
        _cursor = step.end;
        if (step.transfer && !step.transfer()) rc = NVD_RMAPI_ERROR_INVALID_COMMAND;
        if (step.wait) {
            NVDMTLCommandQueue *queue = _nvdQueue;
            if ([step.event deferUntil:step.value resume:^{ [queue drain]; }]) return NO;
        } else if (step.event) {
            [step.event signal:step.value];
        }
    }
    _gpuEndTime = nvdHostTimeSeconds();
    if (_gpuEndTime < _gpuStartTime) _gpuEndTime = _gpuStartTime;
    if (rc == 0 && !unlockFailed && !storeFailed) {
        @synchronized (_encoderInfos) {
            for (NVDMTLCommandBufferEncoderInfo *info in _encoderInfos)
                info.errorState = MTLCommandEncoderErrorStateCompleted;
        }
        // This backend submits synchronously. The drawable can consume the
        // IOSurface once the fence and staging-to-surface store have finished.
        for (dispatch_block_t presentation in _presentations)
            presentation();
        _nvdStatus = MTLCommandBufferStatusCompleted;
    } else {
        const BOOL timedOut = (rc == NVD_RMAPI_ERROR_TIMEOUT);
        NSString *description = _renderPassFailure ?: @"Backend command submission failed";
        if (timedOut) description = @"GPU completion timed out; command queue retired";
        if (loadFailed) description = @"Could not load existing pixels from IOSurface";
        if (unlockFailed && rc == 0) description = @"Could not release IOSurface read lock";
        if (storeFailed) description = @"Could not store rendered pixels to IOSurface";
        NSMutableDictionary *userInfo = [NSMutableDictionary dictionaryWithDictionary:@{
            NSLocalizedDescriptionKey : description,
            @"NVDBackendStatus" : @(rc)
        }];
        if (_errorOptions & MTLCommandBufferErrorOptionEncoderExecutionStatus) {
            NSArray<NVDMTLCommandBufferEncoderInfo *> *infos = nil;
            @synchronized (_encoderInfos) {
                if (_encoderInfos.count == 0) {
                    NVDMTLCommandBufferEncoderInfo *fallback =
                        [[NVDMTLCommandBufferEncoderInfo alloc] initWithLabel:self.label ?: @"CommandBuffer"];
                    fallback.errorState = MTLCommandEncoderErrorStateFaulted;
                    infos = @[fallback];
                } else {
                    for (NSUInteger i = 0; i < _encoderInfos.count; i++) {
                        _encoderInfos[i].errorState = (i + 1 == _encoderInfos.count)
                            ? MTLCommandEncoderErrorStateFaulted
                            : MTLCommandEncoderErrorStateAffected;
                    }
                    infos = [_encoderInfos copy];
                }
            }
            userInfo[MTLCommandBufferEncoderInfoErrorKey] = infos;
        }
        _nvdError = [NSError errorWithDomain:MTLCommandBufferErrorDomain
                                        code:timedOut ? MTLCommandBufferErrorTimeout : MTLCommandBufferErrorInternal
                                    userInfo:userInfo];
        _nvdStatus = MTLCommandBufferStatusError;
    }

    _iosurfaceSources = nil;
    _iosurfaceTargets = nil;
    _presentations = nil;
    _boundaries = nil;
    [self dispatchHandlers:_completedHandlers];
    if (!_completedLeft) {
        _completedLeft = YES;
        dispatch_group_leave(_completed);
    }
    return YES;
}

- (void)waitUntilScheduled
{
    dispatch_group_wait(_scheduled, DISPATCH_TIME_FOREVER);
}

- (void)waitUntilCompleted
{
    dispatch_group_wait(_completed, DISPATCH_TIME_FOREVER);
}

@end
