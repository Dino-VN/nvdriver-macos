// SPDX-License-Identifier: MIT

void NVDAccel2::setPipeReady(bool ready)
{
    __atomic_store_n(&pipeReady_, ready, __ATOMIC_RELEASE);
    setProperty("NVDDisplayPipeReady", ready ? kOSBooleanTrue : kOSBooleanFalse);
}

void NVDAccel2DisplayMachine::init(IOGraphicsAccelerator2 *owner)
{
    IOAccelDisplayMachine::init(owner);
    owner_ = OSDynamicCast(NVDAccel2, owner);
}

bool NVDAccel2DisplayMachine::start(IOPCIDevice *pci)
{
    // Single-display bring-up is separate from the offscreen Metal probe.
    if (!owner_ || !__atomic_load_n(&owner_->displayEnabled_, __ATOMIC_ACQUIRE)) return true;
    return IOAccelDisplayMachine::start(pci);
}

void NVDAccel2DisplayMachine::stop()
{
    if (owner_) owner_->setPipeReady(false);
    if (attached_) {
        attached_ = false;
        IOAccelDisplayMachine::stop();
    }
}

bool NVDAccel2DisplayMachine::displayModeWillChange()
{
    if (owner_) owner_->setPipeReady(false);
    return owner_ != nullptr;
}

bool NVDAccel2DisplayMachine::displayModeDidChange()
{
    // 25G342 0x14b73342 calls each pipe's displayModeDidChange next.
    // The pipe publishes readiness after preparing the framebuffer.
    return owner_ != nullptr;
}

bool NVDAccel2DisplayMachine::found_framebuffer(IOFramebuffer *fb)
{
    if (!owner_ || !fb || fb->isInactive() || !fb->metaCast("NVDFramebuffer") ||
        !fb->getProvider() || fb->getProvider() != owner_->getProvider() ||
        !__atomic_load_n(&owner_->displayEnabled_, __ATOMIC_ACQUIRE) ||
        !nvdpipe::stageTwo(fb)) return false;
    if (attached_) return true;

    // 25G342 IOAccelDisplayPipe::init dereferences slot 282's result
    // unconditionally. found_framebuffer stores slot 289's result and
    // increments the count even on failure. Construct both before handing
    // them over to the family. initializeConfigStructure sets one head.
    auto *resource = owner_->IOGraphicsAccelerator2::createResource(nullptr, 0x40);
    if (!resource) return false;
    owner_->reservedResource_ = resource;
    auto *pipe = owner_->IOGraphicsAccelerator2::createDisplayPipe(fb, 0);
    if (owner_->reservedResource_) {
        owner_->reservedResource_ = nullptr;
        resource->release();
        if (pipe) pipe->release();
        return false;
    }
    if (!pipe) return false;
    owner_->reservedPipe_ = pipe;
    const bool accepted = IOAccelDisplayMachine::found_framebuffer(fb);
    if (owner_->reservedPipe_) {
        owner_->reservedPipe_ = nullptr;
        pipe->release();
        return false;
    }
    attached_ = accepted;
    if (accepted) static_cast<NVDAccel2DisplayPipe *>(pipe)->adoptMode(owner_);
    return accepted;
}

IOAccelResource2 *NVDAccel2::createResource(IOAccelShared2 *shared, unsigned type)
{
    if (!shared && type == 0x40 && reservedResource_) {
        auto *resource = reservedResource_;
        reservedResource_ = nullptr;
        return resource;
    }
    // Restrict creation to the measured system-backed paths. 25G342
    // newResourceWithIOSurface(DeviceCache) uses 0x82 (0x80 for the cache),
    // newDataBufferResource uses 0xa. The reserved framebuffer is private.
    if (type != 0x80 && type != 0x82 && type != 0xa) return nullptr;
    return IOGraphicsAccelerator2::createResource(shared, type);
}

IOAccelDisplayPipe *NVDAccel2::createDisplayPipe(IOFramebuffer *fb, unsigned index)
{
    auto *pipe = reservedPipe_;
    if (!pipe || index || pipe->getFramebuffer() != fb) return nullptr;
    reservedPipe_ = nullptr;
    return pipe;
}

unsigned NVDAccel2::resourceTypeForIOSurface(IOSurface *surface)
{
    // 25G342 resourceTypeForIOSurface returns 0x80 (system) or 0xc0
    // (separate video allocation). allocMemory checks bit 6. Use the
    // IOSurface's original descriptor for unprotected linear surfaces.
    if (surface && !surface->getProtectionOptions() && !surface->isTiled())
        return 0x80;
    // The separate video allocation type is rejected by createResource.
    return 0xc0;
}

IOAccelVidMemory *NVDAccel2::createVidMemory(IOAccelShared2 *shared, IOAccelResource2 *resource,
                                             unsigned long long bytes, void *options)
{
    // Only withPhysicalAddress requests an already-owned range without
    // a shared object, resource or allocation parameter (0x14bbabce).
    if (shared || resource || options || !bytes) return nullptr;
    return IOGraphicsAccelerator2::createVidMemory(nullptr, nullptr, bytes, nullptr);
}

IOAccelVidMemory *NVDAccel2DisplayMachine::initFramebufferResource(
    unsigned head, unsigned plane, IOFramebuffer *fb, IOAccelResource2 *resource)
{
    auto *target = OSDynamicCast(NVDAccel2Resource, resource);
    if (!owner_ || head || plane || !target) return nullptr;
    return target->bindFramebuffer(owner_, fb);
}

void NVDAccel2DisplayMachine::destroyFramebufferResource(
    unsigned head, unsigned plane, IOFramebuffer *, IOAccelResource2 *resource)
{
    if (head || plane || !owner_) return;
    owner_->setPipeReady(false);
    if (auto *target = OSDynamicCast(NVDAccel2Resource, resource)) target->unbindFramebuffer();
}
