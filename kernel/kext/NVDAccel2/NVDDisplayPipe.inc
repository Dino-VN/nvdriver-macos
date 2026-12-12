// SPDX-License-Identifier: MIT
// Included after the NVDAccel2Resource definition.
#include "NVDDisplayPipe.hpp"

#if defined(KERNEL)
#include <IOKit/graphics/IOFramebuffer.h>
#include <IOKit/IOMemoryDescriptor.h>
#include <libkern/c++/OSNumber.h>
#include <mach/task.h>

OSDefineMetaClassAndStructors(NVDAccel2DisplayPipe, IOAccelDisplayPipe)

// Nonvirtual accessors only. See docs/IOACCEL2-PIPE.md for 25G342 addresses.
// No vendor subclass, construction or direct IOSurface storage access.
class IOSurface {
public:
    // BootKC 25G342, see docs/IOACCEL2-IMPORT.md for the queue accessors.
    void release() const;
    bool prohibitsUseCount() const;
    void increment_use_count();
    void decrement_use_count();
    uint64_t getAllocSize() const;
    uint32_t getSliceCount() const;
    uint64_t getProtectionOptions() const;
    IOMemoryDescriptor *getMemoryDescriptor() const;
    uint32_t getPixelFormat() const;
    uint32_t getPlaneCount() const;
    uint64_t getPlaneOffset(unsigned) const;
    uint64_t getPlaneSize(unsigned) const;
    uint64_t getPlaneWidth(unsigned) const;
    uint64_t getPlaneHeight(unsigned) const;
    uint64_t getPlaneBytesPerRow(unsigned) const;
    uint16_t getPlaneBytesPerElement(unsigned) const;
    uint8_t getPlaneElementWidth(unsigned) const;
    uint8_t getPlaneElementHeight(unsigned) const;
    bool isTiled();
};

class IOAccelDisplayPipeTransaction2 {
public:
    unsigned getTransactionID() const;
    uint64_t getTransactionDirtyBits() const;
    unsigned getTransactionOptions() const;
    unsigned getPlaneTransactionOptions(unsigned) const;
    IOSurface *getPlaneIOSurface(unsigned, unsigned) const;
    IOAccelResource2 *getPlaneResource(unsigned, unsigned) const;
};

#endif

namespace nvdpipe {

static bool hasFullFrame(IOAccelDisplayPipeTransaction2 *transaction, uint32_t width, uint32_t height)
{
    // The getPlane{Src,Dst}Rect functions return in XMM0/XMM1. Read the
    // same bytes as integer data. SKC 0x14bb405c/0x14bb4078 read plane 0
    // from *(transaction+0x38) + 0x48/+0x58. No user pointers are followed.
    const uint8_t *planes = nullptr;
    __builtin_memcpy(&planes, reinterpret_cast<const uint8_t *>(transaction) + 0x38, sizeof(planes));
    if (!planes) return false;
    RectBits src, dst;
    __builtin_memcpy(&src, planes + 0x48, sizeof(src));
    __builtin_memcpy(&dst, planes + 0x58, sizeof(dst));
    return fullFrame(src, width, height) && fullFrame(dst, width, height);
}

static bool stageTwo(IOFramebuffer *fb)
{
    // NVDFramebuffer.cpp::syncFromNvdCore publishes this after the
    // NVDCore scanout snapshot has been adopted.
    if (!fb || fb->isInactive() || !fb->metaCast("NVDFramebuffer")) return false;
    auto *stage = fb->copyProperty("NVDStage");
    auto *number = OSDynamicCast(OSNumber, stage);
    const bool ready = number && number->unsigned32BitValue() == 2;
    if (stage) stage->release();
    return ready;
}

static IOReturn copyFrame(NVDAccel2Resource *resource, IOMemoryDescriptor *input,
                          IOMemoryDescriptor *output,
                          const IOPixelInformation &pixel, uint64_t pitch,
                          uint64_t inputSize, uint64_t outputSize)
{
    // IOSurface owns input for the prepared transaction. The SDK's
    // IOMemoryDescriptor::createMappingInTask retains descriptors while
    // mapped. Match NVDXnuHal.cpp's BAR1 write-combined cache policy.
    auto *src = input->createMappingInTask(kernel_task, 0, kIOMapAnywhere | kIOMapReadOnly,
                                           0, inputSize);
    if (!src) return kIOReturnNoMemory;
    auto *dst = output->createMappingInTask(kernel_task, 0, kIOMapAnywhere | kIOMapWriteCombineCache,
                                            0, outputSize);
    IOReturn status = kIOReturnNoMemory;
    if (dst) {
        auto *from = reinterpret_cast<const uint8_t *>(src->getVirtualAddress());
        auto *to = reinterpret_cast<uint8_t *>(dst->getVirtualAddress());
        if (from && to) {
            status = resource->present(pixel, from, to, pitch, src->getLength(), dst->getLength())
                ? kIOReturnSuccess : kIOReturnOffline;
        }
    }
    if (dst) dst->release();
    src->release();
    return status;
}

static bool canPublish(IOFramebuffer *fb)
{
    return stageTwo(fb) && nvdresource::verifiedBar1(fb);
}

} // namespace nvdpipe

void NVDAccel2::setDisplayEnabledLocked(bool enabled, bool initial)
{
    // A disabled pipe may never receive another mode callback.
    __atomic_store_n(&displayEnabled_, enabled, __ATOMIC_RELEASE);
    if (initial || !enabled) setPipeReadyLocked(false);
    setProperty("NVDDisplayPipeEnabled", enabled ? kOSBooleanTrue : kOSBooleanFalse);
}

void NVDAccel2::setPipeReadyLocked(bool ready)
{
    // Serialize mode callbacks with refreshMetal and stop. Discovery keys
    // (docs/METAL-PLUGIN-ABI.md) must disappear together on any failure.
    ready = ready && __atomic_load_n(&displayEnabled_, __ATOMIC_ACQUIRE);
    if (ready) {
        auto *caps = OSDictionary::withCapacity(2);
        // Publish the displayable flag last, only after the full dictionary is visible.
        ready = caps && caps->setObject("DisplayPipeSupported", kOSBooleanTrue) &&
                caps->setObject("TransactionsSupported", kOSBooleanTrue) &&
                setProperty("IOAccelDisplayPipeCapabilities", caps) &&
                setProperty("GPUDCCDisplayable", kOSBooleanTrue);
        if (caps) caps->release();
    }
    __atomic_store_n(&pipeReady_, ready, __ATOMIC_RELEASE);
    if (!ready) {
        removeProperty("GPUDCCDisplayable");
        removeProperty("IOAccelDisplayPipeCapabilities");
    }
    setProperty("NVDDisplayPipeReady", ready ? kOSBooleanTrue : kOSBooleanFalse);
}

void NVDAccel2DisplayPipe::adoptMode(NVDAccel2 *owner)
{
    owner_ = owner;
    // No change notification is guaranteed when matching after GOP takeover.
    // The family can have activated this pipe before it is handed back to us.
    // In that case do not re-prepare the already-active resource, but publish
    // readiness immediately so the type-4 client gate cannot remain closed.
    if (!isActive()) {
        displayModeDidChange();
    } else if (owner_) {
        owner_->setPipeReady(nvdpipe::canPublish(getFramebuffer()));
    }
}

void NVDAccel2DisplayPipe::displayModeDidChange()
{
    // Family sets isActive only after resource binding and prepare succeed
    // (0x14baf60b). Publish that result, never a speculative allocation.
    IOAccelDisplayPipe::displayModeDidChange();
    if (owner_) owner_->setPipeReady(isActive() && nvdpipe::canPublish(getFramebuffer()));
}

IOReturn NVDAccel2DisplayPipe::process(IOAccelDisplayPipeTransaction2 *tx, bool present)
{
    if (!tx) return kIOReturnBadArgument;
    if (!owner_ || !__atomic_load_n(&owner_->displayEnabled_, __ATOMIC_ACQUIRE) ||
        !__atomic_load_n(&owner_->pipeReady_, __ATOMIC_ACQUIRE)) return kIOReturnOffline;
    // SKC 0x14bb07da, 0x14bb0cfb and 0x14bb0648: two planes, two
    // resources per plane. Accept plane 0 and an optional disabled plane 1.
    const uint64_t dirty = tx->getTransactionDirtyBits();
    if ((dirty != 1 && dirty != 3) || tx->getTransactionOptions() ||
        tx->getPlaneTransactionOptions(0) || tx->getPlaneTransactionOptions(1) ||
        tx->getPlaneIOSurface(0, 1) || tx->getPlaneIOSurface(1, 0) ||
        tx->getPlaneIOSurface(1, 1) || tx->getPlaneResource(0, 1) ||
        tx->getPlaneResource(1, 0) || tx->getPlaneResource(1, 1)) {
        return kIOReturnUnsupported;
    }

    auto *fb = getFramebuffer();
    if (!nvdpipe::stageTwo(fb)) {
        owner_->setPipeReady(false);
        return kIOReturnOffline;
    }
    IODisplayModeID mode = 0;
    IOIndex depth = 0;
    IOPixelInformation pixel = {};
    if (fb->getCurrentDisplayMode(&mode, &depth) != kIOReturnSuccess ||
        fb->getPixelInformation(mode, depth, kIOFBSystemAperture, &pixel) != kIOReturnSuccess ||
        pixel.bitsPerPixel != 32 || pixel.pixelType != kIORGBDirectPixels ||
        pixel.componentCount != 3 || pixel.bitsPerComponent != 8 ||
        pixel.componentMasks[0] != 0x00ff0000 || pixel.componentMasks[1] != 0x0000ff00 ||
        pixel.componentMasks[2] != 0x000000ff ||
        !nvdpipe::hasFullFrame(tx, pixel.activeWidth, pixel.activeHeight)) {
        return kIOReturnUnsupported;
    }

    auto *surface = tx->getPlaneIOSurface(0, 0);
    auto *source = OSDynamicCast(NVDAccel2Resource, tx->getPlaneResource(0, 0));
    if (!surface || !source ||
        surface->getProtectionOptions() || surface->isTiled() ||
        surface->getPixelFormat() != 'BGRA' || surface->getPlaneCount() ||
        surface->getPlaneOffset(0) || surface->getPlaneElementWidth(0) != 1 ||
        surface->getPlaneElementHeight(0) != 1 || surface->getPlaneBytesPerElement(0) != 4 ||
        surface->getPlaneWidth(0) != pixel.activeWidth ||
        surface->getPlaneHeight(0) != pixel.activeHeight) {
        return kIOReturnUnsupported;
    }

    auto *resource = OSDynamicCast(NVDAccel2Resource, getFramebufferResource(0));
    auto *input = surface->getMemoryDescriptor();
    const uint64_t pitch = surface->getPlaneBytesPerRow(0);
    uint64_t inputSize, outputSize;
    if (!resource || !input ||
        !nvdpipe::visibleSpan(pixel.activeWidth, pixel.activeHeight, pitch,
                              surface->getPlaneSize(0), inputSize) ||
        inputSize > input->getLength()) {
        return kIOReturnBadArgument;
    }
    // The family pairs IOSurface with its device-cache resource at
    // 0x14bb0897–0x14bb08b5. Refuse detached or substituted backing.
    auto *backing = source->copyBacking();
    if (!backing) return kIOReturnOffline;
    if (backing != input) {
        backing->release();
        return kIOReturnUnsupported;
    }
    auto *output = resource->copyBacking();
    if (!output) {
        backing->release();
        return kIOReturnOffline;
    }
    IOReturn result = kIOReturnBadArgument;
    if (output != input && nvdpipe::visibleSpan(pixel.activeWidth, pixel.activeHeight,
                                                pixel.bytesPerRow, output->getLength(), outputSize)) {
        result = present ? nvdpipe::copyFrame(resource, input, output, pixel, pitch,
                                               inputSize, outputSize)
                         : kIOReturnSuccess;
    }
    output->release();
    backing->release();
    return result;
}

IOReturn NVDAccel2DisplayPipe::validateTransaction(IOAccelDisplayPipeTransaction2 *tx)
{
    return process(tx, false);
}

IOReturn NVDAccel2DisplayPipe::performTransaction(IOAccelDisplayPipeTransaction2 *tx)
{
    // 25G342 event_interrupt_gated requeues kIOReturnNotReady indefinitely.
    // Terminal errors are delivered by the family to the submitting client.
    completed_ = false;
    const auto status = process(tx, true);
    if (status == kIOReturnSuccess) {
        completedID_ = tx->getTransactionID();
        completed_ = true;
        // A sparse counter distinguishes a bound pipe from actual copies
        // without doing registry work on every frame.
        ++copiedFrames_;
        if (copiedFrames_ == 1 || !(copiedFrames_ % 60))
            owner_->setProperty("NVDPipeCopiedFrames", copiedFrames_, 64);
    }
    return status;
}

bool NVDAccel2DisplayPipe::isTransactionComplete(IOAccelDisplayPipeTransaction2 *tx)
{
    return tx && completed_ && completedID_ == tx->getTransactionID();
}
