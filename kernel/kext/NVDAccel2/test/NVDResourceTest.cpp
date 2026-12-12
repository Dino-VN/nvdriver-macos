// SPDX-License-Identifier: MIT
// Compile the production resource callbacks with host doubles for the SDK
// and the measured family-owned descriptor, physical base and length fields.
#include <cassert>
#include <cstdint>
#include <cstdio>
#include <cstring>


#define NVD_RESOURCE_TEST 1
#define OSDeclareDefaultStructors(type)
#define OSDefineMetaClassAndStructors(type, parent)
using IOByteCount = uint64_t;
using IODisplayModeID = unsigned;
using IOIndex = unsigned;
constexpr int kIOFBSystemAperture = 0, kIOReturnSuccess = 0, kIORGBDirectPixels = 1;
constexpr int kIOMemoryMapperNone = 1;
struct Object {
    virtual ~Object() = default;
    int refs = 1;
    void retain() { ++refs; }
    void release() { assert(refs); --refs; }
};
Object verified;
auto *kOSBooleanTrue = &verified;
struct OSNumber : Object {
    unsigned value = 2;
    unsigned unsigned32BitValue() { return value; }
} stage;
struct IOMemoryDescriptor : Object {
    uint8_t *pixels = nullptr;
    uint64_t capacity = 0;
    uint64_t getLength() const { return capacity; }
    uint8_t *getVirtualAddress() { return pixels; }
    IOMemoryDescriptor *createMappingInTask(int, int, int, int, uint64_t bytes) {
        if (!pixels || bytes > capacity) return nullptr;
        retain();
        return this;
    }
};
struct IODeviceMemory : IOMemoryDescriptor {
    uint64_t base, length;
    IODeviceMemory(uint64_t start, uint64_t bytes) : base(start), length(bytes) {}
    uint64_t getPhysicalSegment(unsigned offset, uint64_t *len, unsigned options) {
        assert(!offset && options == kIOMemoryMapperNone);
        *len = length;
        return base;
    }
    static IODeviceMemory *withSubRange(IODeviceMemory *, unsigned, uint64_t);
};
IODeviceMemory active(0, 0);
bool failRange = false, failVideo = false;
IODeviceMemory *IODeviceMemory::withSubRange(IODeviceMemory *fb, unsigned offset, uint64_t bytes) {
    assert(!offset && bytes && bytes <= fb->length);
    if (failRange) return nullptr;
    active.base = fb->base;
    active.length = bytes;
    active.retain();
    return &active;
}
struct IOPixelInformation {
    unsigned activeWidth = 1920, activeHeight = 1080, bytesPerRow = 8192;
    unsigned bitsPerPixel = 32, pixelType = kIORGBDirectPixels, bitsPerComponent = 8, componentCount = 3;
    unsigned componentMasks[3] = {0xff0000, 0xff00, 0xff};
};
struct IOGraphicsAccelerator2 {
    int provider = 0;
    int getProvider() { return provider; }
};
struct IOFramebuffer : IOGraphicsAccelerator2 {
    IODeviceMemory fb{0x11000000, 0x2000000}, bar{0x10000000, 0x10000000};
    IOPixelInformation mode;
    bool trusted = true;
    bool isInactive() { return false; }
    bool metaCast(const char *name) { return !strcmp(name, "NVDFramebuffer"); }
    Object *copyProperty(const char *name) {
        if (!strcmp(name, "NVDStage")) { stage.retain(); return &stage; }
        if (!trusted) return nullptr;
        verified.retain();
        return &verified;
    }
    int getCurrentDisplayMode(unsigned *id, unsigned *depth) { *id = 1; *depth = 0; return 0; }
    int getPixelInformation(unsigned, unsigned, int, IOPixelInformation *out) { *out = mode; return 0; }
    IODeviceMemory *getApertureRange(int) { fb.retain(); return &fb; }
    IODeviceMemory *getVRAMRange() { bar.retain(); return &bar; }
};
using U = unsigned long long;
struct IOAccelVidMemory {
    unsigned char padding[0xc8 - sizeof(void *)]{};
    U base = 0, bytes = 0;
    unsigned prepared = 0;
    static IOAccelVidMemory *withPhysicalAddress(IOGraphicsAccelerator2 *, U, U);
    U getLength() { return bytes; }
    bool prepare() { ++prepared; return true; }
    void complete() { assert(prepared); --prepared; }
    virtual bool allocPhysical() = 0;
    virtual void deallocPhysical() = 0;
    virtual U getPhysicalSegment(U, U *) = 0;
};
struct IOAccelSysMemory {
    IOMemoryDescriptor data;
    IOMemoryDescriptor *memoryDescriptor() { return &data; }
};
struct IOAccelResource2 {
    unsigned char padding[0x80 - sizeof(void *)]{};
    IOAccelSysMemory *system = nullptr;
    unsigned familyPrepared = 0;
    virtual bool prepare() { ++familyPrepared; return true; }
    virtual void complete() { assert(familyPrepared); --familyPrepared; }
    virtual void free() {}
    virtual void rebuildPagingBuffer() = 0;
    virtual U getLevelOffset(unsigned char, unsigned char, int *) = 0;
    virtual U getBackingLevelOffset(unsigned char, unsigned char, int *) = 0;
    virtual void calculateIOSurfaceDeviceCacheVRAMBytes(U *, U *) = 0;
    virtual bool addToAperture() = 0;
    virtual void removeFromAperture() = 0;
    virtual IOMemoryDescriptor *getApertureMemoryDescriptor(U *) = 0;
};

#include "../../NVDCore/NVDScanout.hpp"
struct IOService : Object {
    nvdpipe::Scanout front{};
    uint64_t available = 0;
    bool isInactive() const { return false; }
    int callPlatformFunction(const char *name, bool, nvdpipe::Present *req, void *, void *, void *) {
        assert(!strcmp(name, kNVDPresentScanout));
        return req->apply(front, available) ? 0 : -1;
    }
} core;
IOService *copyMapCore(IOGraphicsAccelerator2 *) { core.retain(); return &core; }

#include "../NVDResource.inc"

NVDAccel2VidMemory video;
IOAccelVidMemory *IOAccelVidMemory::withPhysicalAddress(IOGraphicsAccelerator2 *, U addr, U size) {
    if (failVideo) return nullptr;
    video.base = addr;
    video.bytes = size;
    return &video;
}

#include "NVDTransactionTest.inc"

int main() {
    checkTransaction();
    using namespace nvdresource;
    assert(!contains(UINT64_MAX - 3, 5, UINT64_MAX, 1));
    assert(contains(UINT64_MAX - 3, 4, UINT64_MAX, 1));
    assert(!contains(1, 4, 4, 2));
    assert(!activeBytes(65536, 1, 262144, UINT64_MAX));
    assert(!activeBytes(2, 65535, UINT32_MAX - 3, UINT64_MAX));
    assert(!activeBytes(1, 0, 4, 8));
    assert(!activeBytes(5, 2, 16, 32));
    assert(!activeBytes(5, 2, 21, 42));

    IOGraphicsAccelerator2 accel;
    IOFramebuffer fb;
    NVDAccel2Resource resource;
    IOAccelResource2 &r = resource;
    core.front = {fb.fb.base, 1920, 1080, 8192};
    core.available = 8192 * 1080;
    auto bind = [&] { return resource.bindFramebuffer(&accel, &fb); };
    assert(!bind());
    accel.provider = 1;
    fb.provider = 2;
    assert(!bind());
    fb.provider = 1;
    fb.trusted = false;
    assert(!bind());
    fb.trusted = true;
    fb.mode.componentMasks[0] = 0xff;
    assert(!bind());
    fb.mode.componentMasks[0] = 0xff0000;
    fb.bar.length = fb.fb.base - fb.bar.base + 8192 * 1080 - 1;
    assert(!bind());
    ++fb.bar.length;
    --core.available;
    assert(!bind() && core.refs == 1);
    ++core.available;
    failRange = true;
    assert(!bind());
    failRange = false;
    failVideo = true;
    assert(!bind() && !resource.copyBacking() && active.refs == 1);
    failVideo = false;
    for (unsigned i = 0; i < 64; ++i) {
        auto *v = bind();
        assert(v && !bind() && !v->allocPhysical());
        assert(r.prepare() && r.prepare() && v->prepared == 2 && !r.familyPrepared);
        auto *copy = resource.copyBacking();
        assert(copy == &active && active.length == 8192 * 1080 && active.refs == 3);
        U len = 0;
        assert(v->getPhysicalSegment(active.length - 1, &len) == fb.fb.base + active.length - 1 && len == 1);
        assert(!v->getPhysicalSegment(active.length, &len) && !len);
        assert(!r.addToAperture() && !r.getApertureMemoryDescriptor(&len));
        r.complete();
        r.complete();
        assert(!v->prepared);
        resource.unbindFramebuffer();
        assert(!resource.copyBacking() && active.refs == 2);
        copy->release();
        assert(core.refs == 1 && active.refs == 1 && fb.fb.refs == 1 && fb.bar.refs == 1 && verified.refs == 1);
    }
    IOAccelSysMemory system;
    r.system = &system;
    assert(!bind() && r.prepare() && r.familyPrepared == 1);
    auto *copy = resource.copyBacking();
    assert(copy == &system.data && copy->refs == 2);
    copy->release();
    r.complete();
    r.free();
    assert(!r.familyPrepared && system.data.refs == 1);
    puts("PASS: scanout containment, descriptor ownership, failed binding and 64 mode cycles");
}
