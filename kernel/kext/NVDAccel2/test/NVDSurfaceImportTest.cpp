// SPDX-License-Identifier: MIT
// Host doubles for IOSurface, task mapping and deferred cleanup. Exercise
// the production queue entry point and NVDCore's page comparison together.
#include <cstdint>
#include <cstdio>
#include <cassert>
#include <cstring>
#include <initializer_list>
#define OSDeclareDefaultStructors(name)
#define OSDefineMetaClassAndStructors(name, base)

using IOReturn = int;
using IOByteCount = uint64_t;
using task_t = int;
constexpr task_t kernel_task = 1;
static task_t current_task() { return 2; }
constexpr uint64_t MACH_VM_MAX_ADDRESS = 0x7fffffe00000ull, PAGE_SIZE = 4096;
constexpr int kIOReturnSuccess = 0, kIOReturnNotPermitted = -1, kIOReturnNotReady = -2,
              kIOReturnUnsupported = -3, kIOReturnBadArgument = -4, kIOReturnNoMemory = -5;
constexpr int kIOMemoryMapperNone = 0x800, kIODirectionInOut = 3;
static int objects = 0;

struct OSObject {
    int refs = 1;
    OSObject() { ++objects; }
    virtual ~OSObject() { --objects; }
    virtual bool init() { return true; }
    virtual void free() { delete this; }
    void release() {
        assert(refs);
        if (!--refs) free();
    }
    void retain() {
        assert(refs);
        ++refs;
    }
};

using thread_call_param_t = void *;
struct Worker {
    void (*fn)(void *, void *);
    void *arg;
};
using thread_call_t = Worker *;
static bool rejectCleanup = false, denyWrite = false, mismatch = false, shortSpan = false, failCaller = false;
static thread_call_t pending = nullptr;
thread_call_t thread_call_allocate(void (*fn)(void *, void *), void *arg) {
    return rejectCleanup ? nullptr : new Worker{fn, arg};
}
void thread_call_enter(thread_call_t work) {
    assert(!pending);
    pending = work;
}
void thread_call_free(thread_call_t work) { delete work; }
void flush() {
    if (pending) {
        auto work = pending;
        pending = nullptr;
        work->fn(work->arg, nullptr);
    }
}

struct IOMemoryDescriptor : OSObject {
    uint64_t bytes = 8192;
    int dir = kIODirectionInOut;
    bool wired = false, caller = false;
    uint64_t getLength() const { return bytes; }
    int getDirection() const { return dir; }
    static IOMemoryDescriptor *withAddressRange(uint64_t address, uint64_t bytes, int opt, task_t owner) {
        assert(owner == current_task() && address == 0x20000 && opt == kIODirectionInOut);
        if (failCaller) return nullptr;
        auto result = new IOMemoryDescriptor;
        result->caller = true;
        result->bytes = bytes;
        return result;
    }
    int prepare(int opt) {
        assert(!wired && opt == kIODirectionInOut);
        if (denyWrite && caller) return -6;
        wired = true;
        return 0;
    }
    void complete(int opt) {
        assert(wired && opt == kIODirectionInOut);
        wired = false;
    }
    void free() override {
        assert(!wired);
        OSObject::free();
    }
    uint64_t getPhysicalSegment(uint64_t offset, uint64_t *span, int opts) {
        assert(wired && opts == kIOMemoryMapperNone);
        *span = shortSpan && caller && offset == PAGE_SIZE ? PAGE_SIZE - 1 : PAGE_SIZE;
        // The second page is discontiguous, and can be substituted.
        if (mismatch && caller && offset == 4096) return 0x80000;
        return offset == 4096 ? 0x10000 : 0x40000;
    }
};

struct IOService;
struct IOUserClient;
#include "../../NVDCore/NVDQueueBridge.hpp"
#include "../../NVDCore/NVDBackingPages.hpp"

static IOMemoryDescriptor backing;
static OSObject *held = nullptr;
struct IOUserClient {
    int callPlatformFunction(const char *name, bool wait, void *arg, void *, void *, void *) {
        assert(!strcmp(name, kNVDImportQueueSurface) && !wait && !held);
        auto request = static_cast<NVDQueueSurfaceImport *>(arg);
        assert(request->client == 1 && request->device == 2 && request->memory == 3 &&
               request->descriptor == &backing);
        assert(request->caller->wired && request->caller->caller);
        const auto status = backing.prepare(kIODirectionInOut);
        if (status) return status;
        bool ok = nvdSameBackingPages(request->descriptor, request->caller, request->bytes);
        backing.complete(kIODirectionInOut);
        if (!ok) return kIOReturnNotPermitted;
        held = request->surface;
        held->retain();
        return 0;
    }
};

struct IOExternalMethodArguments {
    uint64_t *scalarInput;
    unsigned scalarInputCount = 6, scalarOutputCount = 0, structureInputSize = 0,
             structureInputDescriptor = 0, structureOutputSize = 0, structureOutputDescriptor = 0,
             structureOutputDescriptorSize = 0, structureVariableOutputData = 0, asyncWakePort = 0,
             asyncReferenceCount = 0;
};

struct IOSurface {
    int refs = 0, uses = 0;
    uint32_t fmt = 'BGRA';
    uint64_t pitch = 256, width = 64, height = 32;
    bool prohibited = false, protectedContent = false, tiled = false;
    unsigned planes = 0, slices = 1, offset = 0;
    bool getProtectionOptions() { return protectedContent; }
    bool prohibitsUseCount() { return prohibited; }
    bool isTiled() { return tiled; }
    unsigned getPlaneCount() { return planes; }
    unsigned getSliceCount() { return slices; }
    unsigned getAllocSize() { return 8192; }
    unsigned getPlaneSize(unsigned) { return 8192; }
    unsigned getPlaneOffset(unsigned) { return offset; }
    unsigned getPlaneElementWidth(unsigned) { return 1; }
    unsigned getPlaneElementHeight(unsigned) { return 1; }
    unsigned getPlaneBytesPerElement(unsigned) { return 4; }
    unsigned getPixelFormat() { return fmt; }
    uint64_t getPlaneWidth(unsigned) { return width; }
    uint64_t getPlaneHeight(unsigned) { return height; }
    uint64_t getPlaneBytesPerRow(unsigned) { return pitch; }
    IOMemoryDescriptor *getMemoryDescriptor() {
        assert(uses == 1);
        return &backing;
    }
    void increment_use_count() {
        assert(!uses && refs == 1 && !prohibited);
        ++uses;
    }
    void decrement_use_count() {
        assert(uses == 1 && refs == 1);
        --uses;
    }
    void release() {
        assert(!uses && refs == 1);
        --refs;
    }
} surface;

struct IOSurfaceRoot {
    static IOSurfaceRoot *root() {
        static IOSurfaceRoot r;
        return &r;
    }
    IOSurface *lookupSurface(unsigned id, task_t task) {
        assert(task == current_task());
        if (id != 4) return nullptr;
        ++surface.refs;
        return &surface;
    }
};

#include "../NVDSurfaceImport.inc"

int main() {
    IOUserClient rm;
    uint64_t scalars[] = {1, 2, 3, 4, 8192, 0x20000};
    IOExternalMethodArguments args{scalars};
    int count = 0;
    auto test = [&](bool good, task_t task = current_task()) {
        ++count;
        const auto status = importSurface(&rm, task, &args);
        assert((status == kIOReturnSuccess) == good);
        assert((held != nullptr) == good);
        if (good) {
            // No callback until the final reference, no synchronous surface release.
            assert(!pending && surface.refs == 1 && surface.uses == 1);
            held->release();
            held = nullptr;
            assert(pending && surface.refs == 1 && surface.uses == 1);
        }
        flush();
        assert(!surface.refs && !surface.uses && objects == 1);
    };
    // Alternate formats, retaining the lease until a simulated DMA teardown.
    for (int i = 0; i < 64; ++i) {
        surface.fmt = i % 2 ? 'BGRA' : 'RGBA';
        test(true);
    }
    auto reject = [&](auto &field, auto invalid) {
        const auto original = field;
        field = invalid;
        test(false);
        field = original;
    };

    test(false, kernel_task);
    test(false, 3);
    test(false, 0);
    for (auto &scalar : scalars) {
        reject(scalar, 0);
        reject(scalar, UINT64_MAX);
    }
    for (auto *field :
         {&args.asyncWakePort, &args.asyncReferenceCount, &args.scalarOutputCount, &args.structureInputSize,
          &args.structureInputDescriptor, &args.structureOutputSize, &args.structureOutputDescriptor,
          &args.structureOutputDescriptorSize, &args.structureVariableOutputData})
        reject(*field, 1);
    reject(args.scalarInput, nullptr);
    reject(args.scalarInputCount, 5);
    reject(args.scalarInputCount, 7);
    reject(scalars[5], 0x20001);
    reject(scalars[5], MACH_VM_MAX_ADDRESS - PAGE_SIZE);
    reject(scalars[4], PAGE_SIZE);
    reject(scalars[4], 8193);
    reject(scalars[4], kNVDAccelMaxMapBytes + PAGE_SIZE);
    reject(scalars[3], 55);
    for (auto *flag : {&surface.tiled, &surface.prohibited, &surface.protectedContent, &rejectCleanup,
                       &denyWrite, &mismatch, &shortSpan, &failCaller})
        reject(*flag, true);
    reject(surface.fmt, 'ARGB');
    reject(surface.planes, 1);
    reject(surface.slices, 2);
    reject(surface.offset, 1);
    reject(surface.pitch, 255);
    reject(surface.pitch, 384);
    reject(surface.height, 0);
    reject(surface.width, UINT64_MAX);
    reject(backing.dir, 2);
    reject(backing.bytes, PAGE_SIZE);

    test(true);
    printf("NVDAccel2: %d surface import cases passed\n", count);
}
