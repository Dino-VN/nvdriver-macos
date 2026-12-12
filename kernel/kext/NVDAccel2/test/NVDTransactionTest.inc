// SPDX-License-Identifier: MIT
// Included by NVDResourceTest.cpp after the family resource doubles.
#define OSDynamicCast(type, value) dynamic_cast<type *>(value)
using IOReturn = int;
constexpr int kIOReturnNoMemory = 1, kIOReturnOffline = 2, kIOReturnUnsupported = 3;
constexpr int kIOReturnBadArgument = 4, kIOMapReadOnly = 1, kIOMapAnywhere = 2;
constexpr int kIOMapWriteCombineCache = 4, kernel_task = 0;
class NVDAccel2 : public IOGraphicsAccelerator2 {
public:
    bool displayEnabled_ = true, pipeReady_ = false;
    uint64_t sample = 0;
    void setPipeReady(bool ready) { pipeReady_ = ready; }
    void setProperty(const char *, uint64_t count, unsigned) { sample = count; }
};
struct IOSurface {
    IOMemoryDescriptor *memory;
    bool tiled = false, protectedContent = false;
    uint32_t format = 'BGRA';
    uint64_t getProtectionOptions() const { return protectedContent; }
    bool isTiled() const { return tiled; }
    uint32_t getPixelFormat() const { return format; }
    uint32_t getPlaneCount() const { return 0; }
    uint64_t getPlaneOffset(unsigned) const { return 0; }
    uint64_t getPlaneWidth(unsigned) const { return 1; }
    uint64_t getPlaneHeight(unsigned) const { return 2; }
    uint64_t getPlaneElementWidth(unsigned) const { return 1; }
    uint64_t getPlaneElementHeight(unsigned) const { return 1; }
    uint64_t getPlaneBytesPerElement(unsigned) const { return 4; }
    uint64_t getPlaneBytesPerRow(unsigned) const { return 8; }
    uint64_t getPlaneSize(unsigned) const { return 16; }
    IOMemoryDescriptor *getMemoryDescriptor() const { return memory; }
};
struct IOAccelDisplayPipeTransaction2 {
    unsigned char storage[0x38]{};
    uint8_t *planes = nullptr;
    IOSurface *surface = nullptr;
    IOAccelResource2 *resource = nullptr;
    unsigned id = 1, options = 0;
    unsigned getTransactionID() const { return id; }
    uint64_t getTransactionDirtyBits() const { return 1; }
    unsigned getTransactionOptions() const { return options; }
    unsigned getPlaneTransactionOptions(unsigned) const { return 0; }
    IOSurface *getPlaneIOSurface(unsigned plane, unsigned index) const {
        return !plane && !index ? surface : nullptr;
    }
    IOAccelResource2 *getPlaneResource(unsigned plane, unsigned index) const {
        return !plane && !index ? resource : nullptr;
    }
};
struct IOAccelDisplayPipe {
    IOFramebuffer *fb = nullptr;
    IOAccelResource2 *target = nullptr;
    bool bound = false;
    bool isActive() const { return bound; }
    IOFramebuffer *getFramebuffer() const { return fb; }
    IOAccelResource2 *getFramebufferResource(unsigned) const { return target; }
    virtual void displayModeDidChange() { bound = target && target->prepare(); }
    virtual IOReturn validateTransaction(IOAccelDisplayPipeTransaction2 *) = 0;
    virtual IOReturn performTransaction(IOAccelDisplayPipeTransaction2 *) = 0;
    virtual bool isTransactionComplete(IOAccelDisplayPipeTransaction2 *) = 0;
};
#include "../NVDDisplayPipe.inc"

static void checkTransaction() {
    NVDAccel2 owner;
    IOFramebuffer fb;
    owner.provider = fb.provider = 1;
    fb.mode.activeWidth = 1;
    fb.mode.activeHeight = 2;
    fb.mode.bytesPerRow = 12;
    NVDAccel2Resource src, dst;
    IOAccelSysMemory sys;
    src.system = &sys;
    IOSurface surface{&sys.data};
    uint8_t from[16] = {1,2,3,4,0,0,0,0,5,6,7,8}, to[24]{};
    sys.data.pixels = from;
    sys.data.capacity = sizeof(from);
    active.pixels = to;
    active.capacity = sizeof(to);
    core.front = {fb.fb.base, 1, 2, 12};
    core.available = 24;
    assert(dst.bindFramebuffer(&owner, &fb));
    NVDAccel2DisplayPipe driver;
    IOAccelDisplayPipe &pipe = driver;
    pipe.fb = &fb;
    pipe.target = &dst;
    driver.adoptMode(&owner);
    assert(owner.pipeReady_);
    IOAccelDisplayPipeTransaction2 tx;
    uint8_t plane[0x68]{};
    tx.planes = plane;
    tx.surface = &surface;
    tx.resource = &src;
    nvdpipe::RectBits rect{0, 0, nvdpipe::dimensionBits(1), nvdpipe::dimensionBits(2)};
    memcpy(plane + 0x48, &rect, sizeof(rect));
    memcpy(plane + 0x58, &rect, sizeof(rect));
    assert(!pipe.validateTransaction(&tx) && !to[0] && !pipe.isTransactionComplete(&tx));
    for (; tx.id <= 60; ++tx.id) {
        from[0] = tx.id;
        assert(!pipe.performTransaction(&tx) && pipe.isTransactionComplete(&tx));
        assert(!memcmp(from, to, 4) && !memcmp(from + 8, to + 12, 4));
        assert(!to[4] && !to[11] && !to[16] && !to[23]);
    }
    assert(owner.sample == 60 && !pipe.isTransactionComplete(&tx));
    from[0] = 99;
    ++core.front.base;
    assert(pipe.performTransaction(&tx) == kIOReturnOffline && to[0] == 60);
    --core.front.base;
    ++core.front.pitch;
    assert(pipe.performTransaction(&tx) == kIOReturnOffline && to[0] == 60);
    --core.front.pitch;
    ++core.front.height;
    assert(pipe.performTransaction(&tx) == kIOReturnOffline && to[0] == 60);
    --core.front.height;
    surface.tiled = true;
    assert(pipe.performTransaction(&tx) == kIOReturnUnsupported);
    surface.tiled = false;
    surface.protectedContent = true;
    assert(pipe.validateTransaction(&tx) == kIOReturnUnsupported);
    surface.protectedContent = false;
    surface.format = 'RGBA';
    assert(pipe.validateTransaction(&tx) == kIOReturnUnsupported);
    surface.format = 'BGRA';
    tx.options = 1;
    assert(pipe.validateTransaction(&tx) == kIOReturnUnsupported);
    tx.options = 0;
    plane[0x48] = 1;
    assert(pipe.validateTransaction(&tx) == kIOReturnUnsupported);
    plane[0x48] = 0;
    stage.value = 1;
    assert(pipe.performTransaction(&tx) == kIOReturnOffline);
    stage.value = 2;
    tx.resource = &dst;
    assert(pipe.validateTransaction(&tx) == kIOReturnUnsupported);
    tx.resource = &src;
    active.pixels = nullptr;
    assert(pipe.performTransaction(&tx) == kIOReturnNoMemory);
    assert(!pipe.isTransactionComplete(&tx) && to[0] == 60);
    pipe.target->complete();
    dst.unbindFramebuffer();
    assert(active.refs == 1 && sys.data.refs == 1 && stage.refs == 1);
    puts("PASS: 60 display transactions, padding, completion, offline state and rejected surfaces");
}
