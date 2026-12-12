// SPDX-License-Identifier: MIT

#include "IOAcceleratorFamily2_25G342.hpp"
#include "../NVDCore/NVDQueueBridge.hpp"
#include "NVDDisplayPipe.hpp"
#include "NVDMemoryMap.hpp"
#include "NVDResource.hpp"

#include <IOKit/IOBufferMemoryDescriptor.h>
#include <libkern/c++/OSBoolean.h>
#include <libkern/c++/OSDictionary.h>
#include <libkern/c++/OSSymbol.h>
#include <IOKit/IOLocks.h>
#include <IOKit/IORangeAllocator.h>
#include <IOKit/graphics/IOFramebuffer.h>
#include <IOKit/IOMessage.h>
#include <mach/vm_param.h>
#include <pexpert/pexpert.h>

namespace {

bool bootArgumentIsOne(const char *name)
{
    int value = 0;
    return PE_parse_boot_argn(name, &value, sizeof(value)) && value == 1;
}

bool acceleratorEnabled()
{
    int value = 0;
    return !PE_parse_boot_argn("-nvdoff", &value, sizeof(value)) &&
           !PE_parse_boot_argn("-nvdacceloff", &value, sizeof(value)) &&
           bootArgumentIsOne("nvdaccel2");
}

bool metalPluginEnabled()
{
    // Keep the private Metal plug-in opt-in until the IOAccel resource and
    // surface factories are complete. This mirrors the measured personality
    // gate used by the diagnostic queue and avoids changing the safe display
    // default on a machine whose only adapter is this TU106.
    return bootArgumentIsOne("nvdmetal2");
}

bool corePublished()
{
    auto *matching = IOService::serviceMatching("NVDCore");
    if (!matching) {
        return false;
    }
    mach_timespec_t timeout = {0, 0};
    return IOService::waitForService(matching, &timeout) != nullptr;
}

} // namespace

class NVDAccel2;

class NVDAccel2DisplayMachine final : public IOAccelDisplayMachine {
    OSDeclareDefaultStructors(NVDAccel2DisplayMachine)
public:
    using IOAccelDisplayMachine::init;
    void init(IOGraphicsAccelerator2 *) override;
    bool start(IOPCIDevice *) override;
    void stop() override;
    // 25G342 display_mode_{will,did}_change test AL after slots 269/270.
    // The family drains the pipe before will and rebinds after did.
    bool displayModeWillChange() override;
    bool displayModeDidChange() override;
protected:
    bool found_framebuffer(IOFramebuffer *) override;
    IOAccelVidMemory *initFramebufferResource(unsigned, unsigned, IOFramebuffer *,
                                              IOAccelResource2 *) override;
    void destroyFramebufferResource(unsigned, unsigned, IOFramebuffer *, IOAccelResource2 *) override;
private:
    NVDAccel2 *owner_ = nullptr;
    bool attached_ = false;
};

class NVDAccel2EventMachine final : public IOAccelEventMachineFast2 {
    OSDeclareDefaultStructors(NVDAccel2EventMachine)

public:
    bool init(IOGraphicsAccelerator2 *, unsigned int, int) override;

protected:
    void writeStamp(int, vendevtCommandRec *, unsigned int) override {}
    void prepareBarrier(vendevtBarrierRec *) override {}
    bool completeBarrier(vendevtBarrierRec *) override { return false; }
    void writeBarrierElement(vendevtBarrierRec *, int, unsigned int) override {}
};

class NVDAccel2DiagnosticQueue final : public IOAccelCommandQueue {
    OSDeclareDefaultStructors(NVDAccel2DiagnosticQueue)

public:
    bool attach(IOService *provider) override;
    bool start(IOService *provider) override;
    bool finalize(IOOptionBits options) override;
    void stop(IOService *provider) override;
    IOReturn clientClose() override;
    IOReturn clientMemoryForType(UInt32 type, IOOptionBits *options,
                                 IOMemoryDescriptor **memory) override;
    IOReturn externalMethod(uint32_t selector, IOExternalMethodArguments *args,
                            IOExternalMethodDispatch *dispatch, OSObject *target,
                            void *reference) override;

protected:
    void free() override;

private:
    IOReturn openRMLocked();
    void closeRM();

    IOLock *rmLock_ = nullptr;
    IOUserClient *rm_ = nullptr;
    bool rmReady_ = false;
};

class NVDAccel2 final : public IOGraphicsAccelerator2 {
    OSDeclareDefaultStructors(NVDAccel2)

public:
    using IOGraphicsAccelerator2::newUserClient;
    using IOGraphicsAccelerator2::callPlatformFunction;
    IOReturn callPlatformFunction(const OSSymbol *, bool, void *, void *, void *, void *) override;
    IOService *probe(IOService *, SInt32 *) override;
    bool start(IOService *) override;
    void stop(IOService *) override;
    void free() override;
    IOReturn newUserClient(task_t, void *, UInt32, IOUserClient **) override;

protected:
    IOMemoryDescriptor *getStampMemory(unsigned int *) override;
    IOAccelEventMachine2 *newEventMachine() override;
    IOAccelTask *createUserGPUTask() override;
    void populateAccelConfig(IOAccelConfig *) override;
    bool configureDevice(IOPCIDevice *) override;
    void teardownDevice(IOPCIDevice *) override {}
    IOAccelTask *createKernelGPUTask() override;
    IOAccelDisplayMachine *newDisplayMachine() override;
    IOAccelGLContext2 *newGLContext() override { return nullptr; }
    IOAccelCLContext2 *newCLContext() override { return nullptr; }
    IOAccelSurface *newSurface() override { return nullptr; }
    IOAccel2DContext2 *new2DContext() override { return nullptr; }
    IOAccelVideoContext2 *newVideoContext() override { return nullptr; }
    IOAccelSysMemory *newSysMemory() override { return new NVDAccel2SysMemory; }
    IOAccelVidMemory *newVidMemory() override { return new NVDAccel2VidMemory; }
    IOAccelVidMemory *createVidMemory(IOAccelShared2 *, IOAccelResource2 *,
                                      unsigned long long, void *) override;
    IOAccelResource2 *createResource(IOAccelShared2 *, unsigned int) override;
    IOAccelDisplayPipe *createDisplayPipe(IOFramebuffer *, unsigned int) override;
    IOAccelDisplayPipe *newDisplayPipe() override { return new NVDAccel2DisplayPipe; }
    unsigned int resourceTypeForIOSurface(IOSurface *) override;
    IOAccelResource2 *newResource() override { return new NVDAccel2Resource; }
    IOAccelMemoryMap *newMemoryMap() override { return new NVDAccel2MemoryMap; }
    IOAccelCommandQueue *newCommandQueue() override;

private:
    friend class NVDAccel2EventMachine;
    friend class NVDAccel2DisplayMachine;
    friend class NVDAccel2DisplayPipe;
    void setDisplayEnabledLocked(bool enabled, bool initial = false);
    void setPipeReady(bool);
    void setPipeReadyLocked(bool);
    // Consumed synchronously under the family requestProbe gate.
    IOAccelResource2 *reservedResource_ = nullptr;
    IOAccelDisplayPipe *reservedPipe_ = nullptr;
    bool pipeReady_ = false;
    bool displayEnabled_ = false;

    IOAccelTask *createTask();

    IOBufferMemoryDescriptor *stampMemory_ = nullptr;
    void refreshMetal(bool initial);
    IOLock *publicationLock_ = nullptr;
    bool advertised_ = false;
    bool started_ = false;
};

OSDefineMetaClassAndStructors(NVDAccel2DisplayMachine, IOAccelDisplayMachine)
OSDefineMetaClassAndStructors(NVDAccel2EventMachine, IOAccelEventMachineFast2)
OSDefineMetaClassAndStructors(NVDAccel2DiagnosticQueue, IOAccelCommandQueue)
OSDefineMetaClassAndStructors(NVDAccel2, IOGraphicsAccelerator2)

#include "NVDMemoryMap.inc"
#include "NVDResource.inc"
#include "NVDDisplayPipe.inc"
#include "NVDSurfaceImport.inc"
#include "NVDDisplayMachine.inc"

bool NVDAccel2DiagnosticQueue::attach(IOService *provider)
{
    if (!rmLock_) {
        rmLock_ = IOLockAlloc();
    }
    return rmLock_ && IOAccelCommandQueue::attach(provider);
}

bool NVDAccel2DiagnosticQueue::start(IOService *provider)
{
    if (!IOAccelCommandQueue::start(provider)) {
        return false;
    }
    IOLockLock(rmLock_);
    rmReady_ = true;
    IOLockUnlock(rmLock_);
    return true;
}

IOReturn NVDAccel2DiagnosticQueue::openRMLocked()
{
    if (!rmReady_ || isInactive()) {
        return kIOReturnNotReady;
    }
    if (rm_) {
        return kIOReturnSuccess;
    }
    auto *accelerator = getProvider();
    auto *pci = accelerator ? accelerator->getProvider() : nullptr;
    auto *children = pci ? pci->getChildIterator(gIOServicePlane) : nullptr;
    if (!children) {
        return kIOReturnNotAttached;
    }
    NVDQueueRMOpen request{getOwningTask(), this, nullptr};
    IOReturn result = kIOReturnNotFound;
    while (auto *entry = children->getNextObject()) {
        auto *service = OSDynamicCast(IOService, entry);
        if (service && service->metaCast("NVDCore")) {
            result = service->callPlatformFunction(kNVDOpenQueueRMClient, false,
                                                   &request, nullptr, nullptr, nullptr);
            break;
        }
    }
    children->release();
    rm_ = request.client;
    return result;
}

void NVDAccel2DiagnosticQueue::closeRM()
{
    IOLockLock(rmLock_);
    rmReady_ = false;
    auto *client = rm_;
    rm_ = nullptr;
    if (client) {
        client->clientClose();
        client->release();
    }
    IOLockUnlock(rmLock_);
}

bool NVDAccel2DiagnosticQueue::finalize(IOOptionBits options)
{
    closeRM();
    return IOAccelCommandQueue::finalize(options);
}

void NVDAccel2DiagnosticQueue::stop(IOService *provider)
{
    closeRM();
    IOAccelCommandQueue::stop(provider);
}

IOReturn NVDAccel2DiagnosticQueue::clientClose()
{
    closeRM();
    return IOAccelCommandQueue::clientClose();
}

void NVDAccel2DiagnosticQueue::free()
{
    if (rmLock_) {
        closeRM();
        IOLockFree(rmLock_);
    }
    IOAccelCommandQueue::free();
}

IOReturn NVDAccel2DiagnosticQueue::clientMemoryForType(UInt32 type, IOOptionBits *options,
                                                       IOMemoryDescriptor **memory)
{
    IOLockLock(rmLock_);
    const auto status = rm_ ? rm_->clientMemoryForType(type, options, memory) : kIOReturnNotReady;
    IOLockUnlock(rmLock_);
    return status;
}

IOReturn NVDAccel2DiagnosticQueue::externalMethod(uint32_t selector, IOExternalMethodArguments *args,
                                                  IOExternalMethodDispatch *dispatch, OSObject *target,
                                                  void *reference)
{
    if (selector == kNVDQueueImportSurface ||
        (selector >= kNVDQueueRMBase && selector < kNVDQueueRMBase + kNVDQueueRMCount)) {
        IOLockLock(rmLock_);
        auto status = openRMLocked();
        if (status == kIOReturnSuccess) {
            status = selector == kNVDQueueImportSurface
                ? importSurface(rm_, getOwningTask(), args)
                : rm_->externalMethod(selector - kNVDQueueRMBase, args);
        }
        IOLockUnlock(rmLock_);
        return status;
    }
    switch (selector) {
    case 0: // notification port
    case 3: // queue info
    case 4: // QoS
    case 5: // set/get info
        return IOAccelCommandQueue::externalMethod(selector, args, dispatch, target, reference);
    default:
        // Apple selector 1 takes vendor command descriptors. NVDMetal uses RM.
        return kIOReturnUnsupported;
    }
}

bool NVDAccel2EventMachine::init(IOGraphicsAccelerator2 *accelerator, unsigned int, int stampCount)
{
    auto *nvd = OSDynamicCast(NVDAccel2, accelerator);
    if (!nvd || !nvd->stampMemory_ || stampCount != 1) {
        return false;
    }
    // SKC: createEventMachine supplies the configured stamp count. A zero
    // progress interval skips hardware-progress timers in IOAccelEventMachine2.
    if (!IOAccelEventMachineFast2::init(accelerator, 0, stampCount)) {
        return false;
    }
    auto *stamps = static_cast<volatile unsigned int *>(nvd->stampMemory_->getBytesNoCopy());
    setStampBaseAddress(stamps);
    return true;
}

IOService *NVDAccel2::probe(IOService *provider, SInt32 *score)
{
    if (!acceleratorEnabled()) {
        return nullptr;
    }
    return IOGraphicsAccelerator2::probe(provider, score);
}

bool NVDAccel2::start(IOService *provider)
{
    publicationLock_ = IOLockAlloc();
    if (!publicationLock_ || !acceleratorEnabled() || !IOGraphicsAccelerator2::start(provider)) {
        return false;
    }
    // SKC: the family adds the legacy 2D plugin in start(). This personality
    // exposes the device and shared clients for initial bring-up.
    removeProperty("IOCFPlugInTypes");
    // Set the family's enabled bit before admitting any clients. The fast
    // event machine uses a zero progress interval and starts no work timer.
    // SKC 25G342 exports enableAccelerator, but its lock wrappers are local.
    enableAccelerator();
    __atomic_store_n(&started_, true, __ATOMIC_RELEASE);
    refreshMetal(true);
    registerService();
    return true;
}

void NVDAccel2::refreshMetal(bool initial)
{
    IOLockLock(publicationLock_);
    if (!__atomic_load_n(&started_, __ATOMIC_ACQUIRE)) {
        IOLockUnlock(publicationLock_);
        return;
    }
    // docs/IOACCEL2-DESIGN.md, System Metal discovery. Match the same PCI
    // provider as openRMLocked. Firmware may finish before or after start.
    bool ready = false;
    auto *pci = getProvider();
    auto *children = pci && metalPluginEnabled() ? pci->getChildIterator(gIOServicePlane) : nullptr;
    if (children) {
        while (auto *obj = children->getNextObject()) {
            auto *core = OSDynamicCast(IOService, obj);
            if (core && core->metaCast("NVDCore") && !core->isInactive()) {
                auto *flag = core->copyProperty(kNVDMetalReady);
                ready = flag == kOSBooleanTrue;
                if (flag) flag->release();
                break;
            }
        }
        children->release();
    }
    if (ready && !advertised_) {
        ready = setProperty("MetalPluginClassName", "NVDMTLDevice") &&
                setProperty("MetalPluginName", "NVDMetal");
    }
    if (!ready) {
        removeProperty("MetalPluginName");
        removeProperty("MetalPluginClassName");
    }
    const bool changed = advertised_ != ready;
    advertised_ = ready;
    const bool display = ready && bootArgumentIsOne("nvddisplaypipe");
    setDisplayEnabledLocked(display, initial);
    IOLockUnlock(publicationLock_);
    // 25G342 requestProbe(1) takes the accelerator gate and invokes
    // display-machine start. Also handle an already-running framebuffer.
    if (changed && display && !isInactive()) requestProbe(1);
    if (changed && !initial && !isInactive()) {
        messageClients(kIOMessageServicePropertyChange);
    }
}

IOReturn NVDAccel2::callPlatformFunction(const OSSymbol *name, bool wait, void *p1, void *p2,
                                        void *p3, void *p4)
{
    if (name && name->isEqualTo(kNVDRefreshMetal)) {
        if (!__atomic_load_n(&started_, __ATOMIC_ACQUIRE)) return kIOReturnNotReady;
        refreshMetal(false);
        return kIOReturnSuccess;
    }
    return IOGraphicsAccelerator2::callPlatformFunction(name, wait, p1, p2, p3, p4);
}

void NVDAccel2::stop(IOService *provider)
{
    if (__atomic_exchange_n(&started_, false, __ATOMIC_ACQ_REL)) {
        IOLockLock(publicationLock_);
        removeProperty("MetalPluginName");
        removeProperty("MetalPluginClassName");
        advertised_ = false;
        setDisplayEnabledLocked(false);
        IOLockUnlock(publicationLock_);
        IOGraphicsAccelerator2::stop(provider);
    }
}

void NVDAccel2::free()
{
    if (publicationLock_) IOLockFree(publicationLock_);
    if (stampMemory_) {
        stampMemory_->release();
        stampMemory_ = nullptr;
    }
    IOGraphicsAccelerator2::free();
}

IOReturn NVDAccel2::newUserClient(task_t task, void *security, UInt32 type, IOUserClient **client)
{
    if (!client) {
        return kIOReturnBadArgument;
    }
    *client = nullptr;
    if (!__atomic_load_n(&started_, __ATOMIC_ACQUIRE)) {
        return kIOReturnNotReady;
    }
    // A stale AuxKC can contain NVDAccel2 after NVDCore was removed. Keep the
    // service visible for matching, but refuse every client until the core is
    // actually published.
    if (!corePublished()) {
        return kIOReturnNotReady;
    }
    // SKC 25G342 IOGraphicsAccelerator2::newUserClient case 0x20 allocates
    // and initializes the family's IOAccelSurfaceMTL directly. Its init/start
    // own the task and accelerator lifecycle, so no vendor ABI is required.
    const bool metalSurface = type == 0x20 && bootArgumentIsOne("nvdmetal2");
    // Type 4 still passes the family selector 0 entitlement check.
    const bool display = type == 4 && __atomic_load_n(&displayEnabled_, __ATOMIC_ACQUIRE) &&
                         __atomic_load_n(&pipeReady_, __ATOMIC_ACQUIRE);
    if (type != 5 && type != 6 && !metalSurface && !display &&
        !(type == 8 && (bootArgumentIsOne("nvdqueueprobe") || metalPluginEnabled()))) {
        return kIOReturnUnsupported;
    }
    return IOGraphicsAccelerator2::newUserClient(task, security, type, client);
}

IOAccelCommandQueue *NVDAccel2::newCommandQueue()
{
    return (bootArgumentIsOne("nvdqueueprobe") || metalPluginEnabled())
        ? new NVDAccel2DiagnosticQueue : nullptr;
}

bool NVDAccel2::configureDevice(IOPCIDevice *)
{
    // SKC: IOAccelDevice2::deviceStart retains and maps this descriptor.
    // Use a dedicated zeroed page for the single stamp in the family defaults.
    if (!stampMemory_) {
        stampMemory_ = IOBufferMemoryDescriptor::withOptions(
            kIOMemoryKernelUserShared | kIODirectionInOut, PAGE_SIZE, PAGE_SIZE);
    }
    void *stamps = stampMemory_ ? stampMemory_->getBytesNoCopy() : nullptr;
    if (!stamps) {
        return false;
    }
    bzero(stamps, PAGE_SIZE);
    return true;
}

IOMemoryDescriptor *NVDAccel2::getStampMemory(unsigned int *offset)
{
    if (offset) {
        *offset = 0;
    }
    return stampMemory_;
}

void NVDAccel2::populateAccelConfig(IOAccelConfig *config)
{
    config->driverName = "NVDAccel2";
}

IOAccelDisplayMachine *NVDAccel2::newDisplayMachine()
{
    return new NVDAccel2DisplayMachine;
}

IOAccelEventMachine2 *NVDAccel2::newEventMachine()
{
    return new NVDAccel2EventMachine;
}

IOAccelTask *NVDAccel2::createTask()
{
    // IOAccelTask::init (25G342 0x14b9de6a) retains the allocator at
    // index zero. Its free method drops that retain at 0x14b9e024.
    auto *ranges = IORangeAllocator::withRange(0, PAGE_SIZE);
    if (!ranges) return nullptr;
    ranges->deallocate(kNVDAccelVAStart, kNVDAccelVABytes);
    auto *task = ranges->getFreeCount() == kNVDAccelVABytes ? new IOAccelTask : nullptr;
    if (task && !task->init(this, 1, &ranges)) {
        task->release();
        task = nullptr;
    }
    ranges->release();
    return task;
}

IOAccelTask *NVDAccel2::createKernelGPUTask()
{
    return createTask();
}

IOAccelTask *NVDAccel2::createUserGPUTask()
{
    return createTask();
}
