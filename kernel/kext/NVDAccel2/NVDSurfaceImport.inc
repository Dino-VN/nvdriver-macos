// SPDX-License-Identifier: MIT
// Included after the IOSurface declarations in NVDDisplayPipe.inc.
#if defined(KERNEL)
#include <kern/thread_call.h>

// BootKC 25G342 IOSurface 393.5.11, see docs/IOACCEL2-IMPORT.md.
class IOSurfaceRoot {
public:
    static IOSurfaceRoot *root();
    IOSurface *lookupSurface(unsigned, task_t);
};
#endif

// decrement_use_count can call notifySurface (BootKC 0xffffff8002b9023c).
// The last DMA reference can disappear under NVDCore's lock. A separate
// OSObject keeps this kext live through the one-shot cleanup callback.
class NVDSurfaceRelease final : public OSObject {
    OSDeclareDefaultStructors(NVDSurfaceRelease)
public:
    bool init() override
    {
        if (!OSObject::init()) return false;
        call = thread_call_allocate(finish, this);
        return call != nullptr;
    }

    static void finish(thread_call_param_t context, thread_call_param_t)
    {
        auto *work = static_cast<NVDSurfaceRelease *>(context);
        work->surface->decrement_use_count();
        work->surface->release();
        // SDK kern/thread_call.h permits freeing a call from its callback.
        thread_call_free(work->call);
        work->release();
    }

    thread_call_t call = nullptr;
    IOSurface *surface = nullptr;
};
OSDefineMetaClassAndStructors(NVDSurfaceRelease, OSObject)

class NVDSurfaceLease final : public OSObject {
    OSDeclareDefaultStructors(NVDSurfaceLease)
public:
    // Adopt lookupSurface's retain only on success. Reserve cleanup before
    // touching the use count so final release cannot fail for lack of memory.
    bool adopt(IOSurface *surface)
    {
        if (!OSObject::init()) return false;
        auto *work = new NVDSurfaceRelease;
        if (!work) return false;
        if (!work->init()) {
            work->release();
            return false;
        }
        surface->increment_use_count();
        work->surface = surface;
        call_ = work->call;
        return true;
    }
protected:
    void free() override
    {
        if (call_) thread_call_enter(call_);
        OSObject::free();
    }
private:
    thread_call_t call_ = nullptr;
};
OSDefineMetaClassAndStructors(NVDSurfaceLease, OSObject)

static bool importableSurface(IOSurface *surface, uint64_t bytes)
{
    if (surface->getProtectionOptions() || surface->prohibitsUseCount() ||
        surface->isTiled() || surface->getPlaneCount() || surface->getSliceCount() != 1 ||
        surface->getAllocSize() != bytes || surface->getPlaneSize(0) != bytes ||
        surface->getPlaneOffset(0) || surface->getPlaneElementWidth(0) != 1 ||
        surface->getPlaneElementHeight(0) != 1 || surface->getPlaneBytesPerElement(0) != 4)
        return false;

    // Match NVDMTLResources.m's linear texture bounds and C597 pitch.
    const auto format = surface->getPixelFormat();
    const auto width = surface->getPlaneWidth(0);
    const auto height = surface->getPlaneHeight(0);
    const auto pitch = surface->getPlaneBytesPerRow(0);
    return (format == 'BGRA' || format == 'RGBA') &&
           width && width <= 16384 && height && height <= 16384 &&
           !(pitch & 127) && pitch >= width * 4 && pitch <= bytes / height;
}

static IOReturn importSurface(IOUserClient *rm, task_t owner, IOExternalMethodArguments *args)
{
    if (!rm || !owner || owner == kernel_task || owner != current_task())
        return kIOReturnNotPermitted;
    if (!args || !args->scalarInput || args->scalarInputCount != 6 || args->scalarOutputCount ||
        args->structureInputSize || args->structureInputDescriptor || args->structureOutputSize ||
        args->structureOutputDescriptor || args->structureOutputDescriptorSize ||
        args->structureVariableOutputData || args->asyncWakePort || args->asyncReferenceCount)
        return kIOReturnBadArgument;

    const auto *in = args->scalarInput;
    for (unsigned i = 0; i < 4; ++i)
        if (!in[i] || in[i] > UINT32_MAX) return kIOReturnBadArgument;
    const uint64_t bytes = in[4], address = in[5];
    if (!bytes || bytes > kNVDAccelMaxMapBytes || bytes % PAGE_SIZE ||
        !address || address % PAGE_SIZE || address > MACH_VM_MAX_ADDRESS - bytes)
        return kIOReturnBadArgument;

    auto *root = IOSurfaceRoot::root();
    if (!root) return kIOReturnNotReady;
    auto *surface = root->lookupSurface(static_cast<unsigned>(in[3]), owner);
    if (!surface) return kIOReturnNotPermitted;
    if (!importableSurface(surface, bytes)) {
        surface->release();
        return kIOReturnUnsupported;
    }
    auto *lease = new NVDSurfaceLease;
    if (!lease || !lease->adopt(surface)) {
        if (lease) lease->release();
        surface->release();
        return kIOReturnNoMemory;
    }

    IOReturn status = kIOReturnUnsupported;
    auto *backing = surface->getMemoryDescriptor();
    if (backing && backing->getLength() == bytes &&
        (backing->getDirection() & kIODirectionInOut) == kIODirectionInOut) {
        // SDK IOMemoryDescriptor.h: wire a private descriptor for the task's
        // range. NVDCore serializes prepare on the shared surface descriptor
        // and compares physical pages while both are wired. Only the surface
        // descriptor is eligible for DMA.
        auto *caller = IOMemoryDescriptor::withAddressRange(address, bytes, kIODirectionInOut, owner);
        status = kIOReturnNoMemory;
        if (caller) {
            status = caller->prepare(kIODirectionInOut);
            if (status == kIOReturnSuccess) {
                NVDQueueSurfaceImport request = {
                    static_cast<uint32_t>(in[0]), static_cast<uint32_t>(in[1]),
                    static_cast<uint32_t>(in[2]), bytes, backing, lease, caller
                };
                status = rm->callPlatformFunction(kNVDImportQueueSurface, false, &request,
                                                  nullptr, nullptr, nullptr);
                caller->complete(kIODirectionInOut);
            }
            caller->release();
        }
    }
    lease->release();
    return status;
}
