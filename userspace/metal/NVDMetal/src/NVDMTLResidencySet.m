/* SPDX-License-Identifier: MIT
 *
 * NVDMTLResidencySet: Metal 3.2 (macOS 15+) residency set management.
 *
 * Reference: Apple macOS 26.5 SDK Metal/MTLResidencySet.h.
 */

#import "NVDMTLMetal3.h"

@implementation NVDMTLResidencySet {
    NVDMTLDevice *_device;
    NSString *_label;
    NSMutableOrderedSet<id<MTLAllocation>> *_committed;
    NSMutableOrderedSet<id<MTLAllocation>> *_staged;
    uint64_t _allocatedSize;
    BOOL _resident;
}

- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                             descriptor:(MTLResidencySetDescriptor *)descriptor
                                  error:(NSError *__autoreleasing _Nullable *)error
{
    if (!device || !descriptor) {
        if (error) {
            *error = [NSError errorWithDomain:@"org.nvdriver.NVDMetal"
                                         code:100
                                     userInfo:@{ NSLocalizedDescriptionKey : @"Invalid device or MTLResidencySetDescriptor" }];
        }
        return nil;
    }
    self = [super init];
    if (!self)
        return nil;

    _device = device;
    _label = [descriptor.label copy];
    NSUInteger cap = descriptor.initialCapacity ? descriptor.initialCapacity : 8;
    _committed = [NSMutableOrderedSet orderedSetWithCapacity:cap];
    _staged = [NSMutableOrderedSet orderedSetWithCapacity:cap];
    _allocatedSize = 0;
    _resident = NO;
    return self;
}

- (id<MTLDevice>)device { return _device; }
- (nullable NSString *)label { return _label; }

- (uint64_t)allocatedSize
{
    @synchronized (self) { return _allocatedSize; }
}

- (BOOL)isResident
{
    @synchronized (self) { return _resident; }
}

- (void)requestResidency
{
    @synchronized (self) { _resident = YES; }
}

- (void)endResidency
{
    @synchronized (self) { _resident = NO; }
}

- (void)addAllocation:(id<MTLAllocation>)allocation
{
    if (!allocation)
        return;
    @synchronized (self) {
        [_staged addObject:allocation];
    }
}

- (void)addAllocations:(const id<MTLAllocation> _Nonnull[_Nonnull])allocations
                 count:(NSUInteger)count
{
    if (!allocations || count == 0)
        return;
    @synchronized (self) {
        for (NSUInteger i = 0; i < count; i++) {
            if (allocations[i])
                [_staged addObject:allocations[i]];
        }
    }
}

- (void)removeAllocation:(id<MTLAllocation>)allocation
{
    if (!allocation)
        return;
    @synchronized (self) {
        [_staged removeObject:allocation];
    }
}

- (void)removeAllocations:(const id<MTLAllocation> _Nonnull[_Nonnull])allocations
                    count:(NSUInteger)count
{
    if (!allocations || count == 0)
        return;
    @synchronized (self) {
        for (NSUInteger i = 0; i < count; i++) {
            if (allocations[i])
                [_staged removeObject:allocations[i]];
        }
    }
}

- (void)removeAllAllocations
{
    @synchronized (self) {
        [_staged removeAllObjects];
    }
}

- (BOOL)containsAllocation:(id<MTLAllocation>)anAllocation
{
    if (!anAllocation)
        return NO;
    @synchronized (self) {
        return [_staged containsObject:anAllocation];
    }
}

- (NSArray<id<MTLAllocation>> *)allAllocations
{
    @synchronized (self) {
        return [_staged.array copy];
    }
}

- (NSUInteger)allocationCount
{
    @synchronized (self) {
        return _staged.count;
    }
}

- (void)commit
{
    @synchronized (self) {
        [_committed removeAllObjects];
        [_committed unionOrderedSet:_staged];
        uint64_t total = 0;
        for (id<MTLAllocation> alloc in _committed) {
            if ([alloc respondsToSelector:@selector(allocatedSize)])
                total += (uint64_t)alloc.allocatedSize;
        }
        _allocatedSize = total;
    }
}

- (NSArray<id<MTLAllocation>> *)committedAllocationsSnapshot
{
    @synchronized (self) {
        return [_committed.array copy];
    }
}

@end
