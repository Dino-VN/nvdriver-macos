// SPDX-License-Identifier: MIT
// Compile the driver implementation against host-only IOAccel and bridge
// doubles. No IOKit linkage, device enumeration or hardware access.
#include <cassert>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <initializer_list>

using task_t = void *;
class IOUserClient;
struct IOService;
struct IOMemoryDescriptor;
struct IOAccelMemoryMap;
struct OSObject {
    virtual ~OSObject() = default;
    unsigned refs = 1;
    void retain() { ++refs; }
    void release() { assert(refs); --refs; }
};
#include "../../NVDCore/NVDQueueBridge.hpp"

#define OSDefineMetaClassAndStructors(child, parent)
#define OSDeclareDefaultStructors(child)
#define OSDynamicCast(type, object) dynamic_cast<type *>(object)
constexpr int PAGE_SIZE = 4096, kIOReturnSuccess = 0, gIOServicePlane = 0;
constexpr unsigned kIODirectionOut = 2, kIODirectionInOut = 3;

struct Iterator : OSObject {
    OSObject *entry = nullptr;
    OSObject *getNextObject() {
        auto *next = entry;
        entry = nullptr;
        return next;
    }
};
struct IOService : OSObject {
    IOService *provider = nullptr;
    Iterator iterator;
    bool inactive = false, mapError = false, unmapError = false, noToken = false, wrongVA = false;
    unsigned maps = 0, unmaps = 0;
    NVDAccelMemoryMapRequest last{};
    IOService *getProvider() { return provider; }
    Iterator *getChildIterator(int) { return &iterator; }
    bool metaCast(const char *name) { return !strcmp(name, "NVDCore"); }
    bool isInactive() { return inactive; }
    int callPlatformFunction(const char *method, bool, NVDAccelMemoryMapRequest *r,
                             void *, void *, void *) {
        if (!strcmp(method, kNVDMapAccelMemory)) {
            assert(!r->token);
            last = *r;
            ++maps;
            if (mapError) return -1;
            if (!noToken) r->token = maps;
            if (wrongVA) r->address += PAGE_SIZE;
            return 0;
        }
        assert(!strcmp(method, kNVDUnmapAccelMemory));
        assert(r->token == maps && r->owner == last.owner && r->accelerator == last.accelerator);
        ++unmaps;
        return unmapError ? -1 : 0;
    }
};
struct IOGraphicsAccelerator2 : IOService {};
struct IORangeAllocator {};
struct IOAccelTask : OSObject {
    IOGraphicsAccelerator2 *owner = nullptr;
    unsigned char opaque[0x168 - 0x18]{};
    IORangeAllocator *ranges = nullptr;
};
struct IOMemoryDescriptor {
    uint64_t length = PAGE_SIZE;
    unsigned direction = kIODirectionInOut;
    uint64_t getLength() const { return length; }
    unsigned getDirection() const { return direction; }
};
struct IOAccelMemory : OSObject {
    unsigned optionsSeen = 0;
    virtual IOAccelMemoryMap *createMappingInTaskAtAddressLength(
        IOAccelTask *, unsigned options, unsigned long long address, unsigned long long length) {
        assert(!address && !length);
        optionsSeen = options;
        return nullptr;
    }
};
struct IOAccelSysMemory : IOAccelMemory {
    IOMemoryDescriptor *descriptor = nullptr;
    uint64_t length = PAGE_SIZE;
    uint64_t getLength() const { return length; }
    IOMemoryDescriptor *memoryDescriptor() const { return descriptor; }
};
struct IOAccelMemoryMap : OSObject {
    unsigned index = 0, prepared = 0, freedRanges = 0;
    uint64_t candidate = kNVDAccelVAStart, address = 0;
    bool committed = false, bypass = false, changeOnUpdate = false;
    virtual bool init(IOGraphicsAccelerator2 *, IOAccelTask *, IOAccelMemory *, unsigned) { return true; }
    virtual bool matchOptionBits(unsigned) = 0;
    virtual bool allocGPUVirtualAddress() { address = candidate; return address != 0; }
    virtual bool reserveGPUVirtualAddress(unsigned long long, unsigned long long) = 0;
    virtual bool redirect(IOAccelMemory *) = 0;
    virtual unsigned long long getLength() const = 0;
    virtual bool commitIntoGPUPageTable() = 0;
    virtual void releaseFromGPUPageTable() = 0;
    virtual void updateGPUPageTable() = 0;
    virtual bool prepare() {
        if (committed) {
            if (changeOnUpdate) address += PAGE_SIZE;
            updateGPUPageTable();
        } else if (!bypass) {
            if (!commitIntoGPUPageTable()) return false;
            committed = true;
        }
        ++prepared;
        return true;
    }
    void complete() { assert(prepared); --prepared; }
    void freeGPUVirtualAddress() { address = 0; ++freedRanges; }
    void evict() { releaseFromGPUPageTable(); committed = false; }
    uint64_t getGPUVirtualAddress() const { return address; }
    unsigned rangeIndex() const { return index; }
    virtual void free() { assert(!prepared); }
};
#include "../NVDMemoryMap.inc"

struct Fixture {
    IOGraphicsAccelerator2 accelerator;
    IOService pci, core;
    IOAccelTask task;
    IORangeAllocator ranges;
    IOMemoryDescriptor descriptor;
    NVDAccel2SysMemory memory;
    NVDAccel2MemoryMap map;

    Fixture() {
        accelerator.provider = &pci;
        pci.iterator.entry = &core;
        task.owner = &accelerator;
        task.ranges = &ranges;
        memory.descriptor = &descriptor;
    }
    bool init(unsigned options = 3) { return map.init(&accelerator, &task, &memory, options); }
    void start(unsigned options = 3) {
        assert(init(options));
        assert(!map.prepare() && map.allocGPUVirtualAddress());
        assert(!map.reserveGPUVirtualAddress(kNVDAccelVAStart, PAGE_SIZE));
        assert(!static_cast<IOAccelMemoryMap &>(map).redirect(&memory));
        assert(!core.maps && core.refs == 2);
    }
    ~Fixture() {
        static_cast<IOAccelMemoryMap &>(map).free();
        assert(core.refs == 1);
        if (map.committed) assert(core.unmaps == core.maps);
    }
};

int main()
{
    {
        Fixture f;
        IOAccelMemory &m = f.memory;
        m.createMappingInTaskAtAddressLength(&f.task, 3, 0, 0);
        assert(m.optionsSeen == 11);
        m.optionsSeen = 0;
        m.createMappingInTaskAtAddressLength(&f.task, 3, 4096, 4096);
        m.createMappingInTaskAtAddressLength(&f.task, 0x13, 0, 0);
        assert(!m.optionsSeen);
        f.start();
        assert(f.map.prepare() && f.map.prepare() && f.core.maps == 1);
        assert(f.core.last.owner == &f.task && f.core.last.accelerator == &f.accelerator);
        assert(f.core.last.memory == &f.descriptor && f.core.last.address == f.map.address);
        assert(!f.core.last.offset && f.core.last.length == PAGE_SIZE && !f.core.last.readOnly);
        f.map.complete();
        f.map.complete();
        f.map.evict();
        f.map.evict();
        assert(f.core.unmaps == 1 && f.map.prepare() && f.core.maps == 2);
        f.map.complete();
    }
    {
        Fixture f;
        f.descriptor.direction = kIODirectionOut;
        f.start(1);
        assert(f.map.matchOptionBits(9) && !f.map.matchOptionBits(3));
        assert(f.map.prepare() && f.core.last.readOnly);
        f.map.complete();
        f.map.changeOnUpdate = true;
        assert(!f.map.prepare() && !f.map.prepared && !f.map.matchOptionBits(1));
    }
    for (auto options : {0u, 2u, 0x13u, 0x23u, 0x43u, 0x80000003u}) {
        Fixture f;
        assert(!f.init(options));
    }
    { Fixture f; f.task.owner = nullptr; assert(!f.init()); }
    { Fixture f; f.task.ranges = nullptr; assert(!f.init()); }
    { Fixture f; f.map.index = 1; assert(!f.init()); }
    { Fixture f; f.descriptor.direction = kIODirectionOut; assert(!f.init()); }
    { Fixture f; f.memory.length = 8192; assert(!f.init()); }
    { Fixture f; f.memory.length = f.descriptor.length = 1; assert(!f.init()); }
    { Fixture f; f.memory.length = f.descriptor.length = kNVDAccelMaxMapBytes + PAGE_SIZE; assert(!f.init()); }
    { Fixture f; f.core.inactive = true; assert(!f.init()); }
    { Fixture f; f.start(); f.memory.descriptor = nullptr; assert(!f.map.prepare() && !f.core.maps); }
    { Fixture f; f.start(); f.map.bypass = true; assert(!f.map.prepare() && !f.map.prepared); }
    { Fixture f; f.start(); f.core.mapError = true; assert(!f.map.prepare() && !f.core.unmaps); }
    { Fixture f; f.start(); f.core.noToken = true; assert(!f.map.prepare() && !f.core.unmaps); }
    { Fixture f; f.start(); f.core.wrongVA = true; assert(!f.map.prepare() && f.core.unmaps == 1); }
    {
        Fixture f;
        f.start();
        assert(f.map.prepare());
        f.map.complete();
        f.core.unmapError = true;
        f.map.evict();
        assert(!f.map.prepare() && !f.map.allocGPUVirtualAddress() && f.core.unmaps == 1);
    }
    for (auto address : {kNVDAccelVAStart - PAGE_SIZE, kNVDAccelVAStart + 1,
                         kNVDAccelVAStart + kNVDAccelVABytes}) {
        Fixture f;
        f.map.candidate = address;
        assert(f.init() && !f.map.allocGPUVirtualAddress() && f.map.freedRanges == 1);
    }
    {
        Fixture f;
        f.map.candidate = kNVDAccelVAStart + kNVDAccelVABytes - kNVDAccelMaxMapBytes;
        f.memory.length = f.descriptor.length = kNVDAccelMaxMapBytes;
        f.start();
        assert(f.map.prepare());
        f.map.complete();
    }
    puts("PASS: NVDAccel2 map lifecycle, ownership, permissions, VA bounds and bridge failures (host mock)");
}
