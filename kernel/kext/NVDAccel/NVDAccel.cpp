#include "NVDAccel.hpp"

#include <IOKit/IOKitKeys.h>
#include <IOKit/IOLib.h>
#include <IOKit/IOMemoryDescriptor.h>
#include <kern/task.h>
#include <libkern/c++/OSBoolean.h>
#include <libkern/c++/OSDictionary.h>
#include <libkern/c++/OSNumber.h>
#include <libkern/c++/OSString.h>
#include <libkern/libkern.h>

#define super IOAccelerator
OSDefineMetaClassAndStructors(NVDAccel, IOAccelerator)

OSDefineMetaClassAndStructors(NVDAccelUserClient, IOUserClient)

namespace {

constexpr const char kModelName[] = "NVIDIA GeForce RTX 2060";
constexpr const char kMetalPluginName[] = "NVDMetal";
constexpr const char kMetalPluginClassName[] = "NVDMTLDevice";
constexpr const char kMetalStatisticsName[] = "MetalStatistics";
constexpr const char kIOGLBundleName[] = "AppleMetalOpenGLRenderer";

class LockGuard {
public:
    explicit LockGuard(IOLock *lock) : fLock(lock) { IOLockLock(fLock); }
    ~LockGuard() { IOLockUnlock(fLock); }

private:
    IOLock *fLock;
};

IOReturn readStructIn(IOExternalMethodArguments *args, void *dst, size_t size) {
    if (!args) {
        return kIOReturnBadArgument;
    }
    if (args->structureInput) {
        if (args->structureInputSize < size) {
            return kIOReturnBadArgument;
        }
        bcopy(args->structureInput, dst, size);
        return kIOReturnSuccess;
    }
    if (args->structureInputDescriptor) {
        if (args->structureInputDescriptor->getLength() < size) {
            return kIOReturnBadArgument;
        }
        if (args->structureInputDescriptor->prepare() != kIOReturnSuccess) {
            return kIOReturnVMError;
        }
        const IOByteCount readBytes =
            args->structureInputDescriptor->readBytes(0, dst, size);
        args->structureInputDescriptor->complete();
        return (readBytes == size) ? kIOReturnSuccess : kIOReturnVMError;
    }
    return kIOReturnBadArgument;
}

IOReturn writeStructOut(IOExternalMethodArguments *args, const void *src,
                        size_t size) {
    if (!args) {
        return kIOReturnBadArgument;
    }
    if (args->structureOutput) {
        if (args->structureOutputSize < size) {
            return kIOReturnBadArgument;
        }
        bcopy(src, args->structureOutput, size);
        return kIOReturnSuccess;
    }
    if (args->structureOutputDescriptor) {
        if (args->structureOutputDescriptorSize < size ||
            args->structureOutputDescriptor->getLength() < size) {
            return kIOReturnBadArgument;
        }
        if (args->structureOutputDescriptor->prepare() != kIOReturnSuccess) {
            return kIOReturnVMError;
        }
        const IOByteCount written =
            args->structureOutputDescriptor->writeBytes(0, src, size);
        args->structureOutputDescriptor->complete();
        return (written == size) ? kIOReturnSuccess : kIOReturnVMError;
    }
    return kIOReturnBadArgument;
}

bool setDictNumber64(OSDictionary *dict, const char *key, uint64_t value) {
    OSNumber *num = OSNumber::withNumber(value, 64);
    if (!num) {
        return false;
    }
    const bool ok = dict->setObject(key, num);
    num->release();
    return ok;
}

bool setDictNumber32(OSDictionary *dict, const char *key, uint32_t value) {
    OSNumber *num = OSNumber::withNumber(value, 32);
    if (!num) {
        return false;
    }
    const bool ok = dict->setObject(key, num);
    num->release();
    return ok;
}

} // namespace

// ---------------------------------------------------------------------------
// NVDAccel (IOAccelerator)
// ---------------------------------------------------------------------------

// NVDAccel is opt-in. The first hardware boot (2026-12-09) showed that once an
// IOAccelerator publishes MetalPluginName, WindowServer loads the plugin during
// CoreDisplay init and a failing plugin crash-loops the login screen. Until the
// Metal driver renders on real hardware, NVDAccel only attaches with
// nvdaccel=1, and only advertises the Metal plugin with nvdmetal=1.
bool NVDAccel::isDisabledByBootArg() {
    int value = 0;
    if (PE_parse_boot_argn("-nvdoff", &value, sizeof(value))) {
        return true;
    }
    if (PE_parse_boot_argn("-nvdacceloff", &value, sizeof(value))) {
        return true;
    }
    value = 0;
    if (!PE_parse_boot_argn("nvdaccel", &value, sizeof(value)) || value == 0) {
        return true;
    }
    return false;
}

static bool metalPluginEnabledByBootArg() {
    int value = 0;
    return PE_parse_boot_argn("nvdmetal", &value, sizeof(value)) && value != 0;
}

bool NVDAccel::verifyPciIdentity(IOPCIDevice *pci, uint16_t *vendorOut,
                                 uint16_t *deviceOut, uint8_t *revOut) {
    if (!pci) {
        return false;
    }
    // Read-only PCI config space access; NVDAccel never opens IOPCIDevice or
    // touches BAR0 MMIO (NVDCore owns the device).
    const uint16_t vendor = pci->configRead16(kIOPCIConfigVendorID);
    const uint16_t device = pci->configRead16(kIOPCIConfigDeviceID);
    const uint8_t rev = pci->configRead8(kIOPCIConfigRevisionID);

    if (vendorOut) {
        *vendorOut = vendor;
    }
    if (deviceOut) {
        *deviceOut = device;
    }
    if (revOut) {
        *revOut = rev;
    }
    return (vendor == kNvidiaVendorID && device == kTu106DeviceID);
}

bool NVDAccel::init(OSDictionary *dictionary) {
    if (!super::init(dictionary)) {
        return false;
    }
    fPciDevice = nullptr;
    fLock = nullptr;
    fClients = nullptr;
    fStopping = false;

    fVendorID = 0;
    fDeviceID = 0;
    fRevisionID = 0;
    fBar1Bytes = 0;
    fVramBytes = 0;
    fVramMB = 0;
    fAccelID = 0;
    fHasAccelID = false;

    fNextObjectID = 1;
    fNextGidBase = 0x1000000ULL;
    fLoggedUnsupportedMask = 0;
    return true;
}

IOService *NVDAccel::probe(IOService *provider, SInt32 *score) {
    if (isDisabledByBootArg()) {
        IOLog("NVDAccel: disabled (needs nvdaccel=1; -nvdoff/-nvdacceloff override)\n");
        return nullptr;
    }

    auto *pci = OSDynamicCast(IOPCIDevice, provider);
    uint16_t vendor = 0;
    uint16_t device = 0;
    if (!verifyPciIdentity(pci, &vendor, &device, nullptr)) {
        IOLog("NVDAccel: probe rejected non-TU106 provider (vendor=0x%04x device=0x%04x)\n",
              vendor, device);
        return nullptr;
    }

    return super::probe(provider, score);
}

bool NVDAccel::publishProperties() {
    if (!setProperty("model", kModelName) ||
        !setProperty("VRAM,totalMB", fVramMB, 32) ||
        !setProperty("NVDStage", 1U, 32)) {
        return false;
    }
    if (metalPluginEnabledByBootArg()) {
        if (!setProperty("MetalPluginName", kMetalPluginName) ||
            !setProperty("MetalPluginClassName", kMetalPluginClassName) ||
            !setProperty("MetalStatisticsName", kMetalStatisticsName) ||
            !setProperty("IOGLBundleName", kIOGLBundleName)) {
            return false;
        }
        IOLog("NVDAccel: nvdmetal=1, advertising Metal plugin %s/%s\n",
              kMetalPluginName, kMetalPluginClassName);
    } else {
        IOLog("NVDAccel: Metal plugin not advertised (set nvdmetal=1 to enable)\n");
    }

    OSDictionary *perfStats = OSDictionary::withCapacity(5);
    if (!perfStats) {
        return false;
    }
    const bool statsOk =
        setDictNumber64(perfStats, "vramFreeBytes", fVramBytes) &&
        setDictNumber64(perfStats, "vramUsedBytes", 0ULL) &&
        setDictNumber32(perfStats, "allocCount", 0U) &&
        setDictNumber32(perfStats, "Device Utilization %", 0U) &&
        setDictNumber64(perfStats, "hardwareWaitTime", 0ULL);
    if (statsOk) {
        setProperty("PerformanceStatistics", perfStats);
    }
    perfStats->release();
    return statsOk;
}

bool NVDAccel::start(IOService *provider) {
    if (isDisabledByBootArg()) {
        IOLog("NVDAccel: disabled (needs nvdaccel=1; -nvdoff/-nvdacceloff override)\n");
        return false;
    }

    auto *pci = OSDynamicCast(IOPCIDevice, provider);
    if (!verifyPciIdentity(pci, &fVendorID, &fDeviceID, &fRevisionID)) {
        IOLog("NVDAccel: start rejected unexpected PCI device (vendor=0x%04x device=0x%04x)\n",
              fVendorID, fDeviceID);
        return false;
    }

    fLock = IOLockAlloc();
    if (!fLock) {
        IOLog("NVDAccel: failed to allocate lock\n");
        return false;
    }

    if (!super::start(provider)) {
        IOLockFree(fLock);
        fLock = nullptr;
        return false;
    }

    fPciDevice = pci;

    // Read-only BAR1 size lookup; Stage 1 does not touch BAR0 MMIO or GSP-RM.
    // On TU106 without Resizable BAR, BAR1 is 256 MiB while physical VRAM is
    // 6144 MiB (6 GiB). Stage 2 will query exact VRAM size from NVDCore.
    if (IODeviceMemory *bar1 =
            fPciDevice->getDeviceMemoryWithRegister(kIOPCIConfigBaseAddress1)) {
        fBar1Bytes = static_cast<uint64_t>(bar1->getLength());
    }
    const uint64_t defaultVramBytes =
        static_cast<uint64_t>(kTu106DefaultVramMB) * 1024ULL * 1024ULL;
    fVramBytes = (fBar1Bytes > defaultVramBytes) ? fBar1Bytes : defaultVramBytes;
    fVramMB = static_cast<uint32_t>(fVramBytes / (1024ULL * 1024ULL));

    if (IOAccelerator::createAccelID(0, &fAccelID) == kIOReturnSuccess) {
        fHasAccelID = true;
    }

    if (!publishProperties()) {
        IOLog("NVDAccel: failed to publish IORegistry properties\n");
        if (fHasAccelID) {
            IOAccelerator::releaseAccelID(0, fAccelID);
            fHasAccelID = false;
        }
        fPciDevice = nullptr;
        super::stop(provider);
        IOLockFree(fLock);
        fLock = nullptr;
        return false;
    }

    IOLog("NVDAccel: Stage 1 IOAccelerator started for TU106 (%04x:%04x rev 0x%02x, "
          "VRAM=%u MiB, BAR1=%llu MiB, accelID=%d, plugin=%s/%s)\n",
          fVendorID, fDeviceID, fRevisionID, fVramMB,
          static_cast<unsigned long long>(fBar1Bytes >> 20), fAccelID,
          kMetalPluginName, kMetalPluginClassName);

    registerService();
    return true;
}

void NVDAccel::stop(IOService *provider) {
    if (fLock) {
        LockGuard lock(fLock);
        fStopping = true;
        for (auto *client = fClients; client; client = client->fNextClient) {
            client->closeLocked();
        }
    } else {
        fStopping = true;
    }

    if (fHasAccelID) {
        IOAccelerator::releaseAccelID(0, fAccelID);
        fHasAccelID = false;
    }

    fPciDevice = nullptr;
    super::stop(provider);
}

void NVDAccel::free() {
    if (fHasAccelID) {
        IOAccelerator::releaseAccelID(0, fAccelID);
        fHasAccelID = false;
    }
    if (fLock) {
        IOLockFree(fLock);
        fLock = nullptr;
    }
    super::free();
}

void NVDAccel::logUnsupportedClientOnce(UInt32 type) {
    uint32_t bit = 0;
    const char *label = "unknown";
    switch (type) {
    case kClientTypeSurface:
        bit = (1U << 0);
        label = "IOAccelSurface (Stage 2)";
        break;
    case kClientTypeSurfaceMTL:
        bit = (1U << 1);
        label = "IOAccelSurfaceMTL (Stage 2)";
        break;
    case 6:
        bit = (1U << 2);
        label = "IOAccelSharedUserClient2 (Option B / Stage 2)";
        break;
    case 8:
        bit = (1U << 3);
        label = "IOAccelCommandQueue (Option B / Stage 2)";
        break;
    default:
        bit = (1U << 31);
        label = "unimplemented client type";
        break;
    }

    bool shouldLog = false;
    if (fLock) {
        LockGuard lock(fLock);
        if ((fLoggedUnsupportedMask & bit) == 0) {
            fLoggedUnsupportedMask |= bit;
            shouldLog = true;
        }
    }
    if (shouldLog) {
        IOLog("NVDAccel: rejecting unsupported user client type=0x%x (%s) in Stage 1\n",
              static_cast<unsigned int>(type), label);
    }
}

IOReturn NVDAccel::newUserClient(task_t owningTask, void *securityID,
                                 UInt32 type, OSDictionary *properties,
                                 IOUserClient **handler) {
    if (!handler || !owningTask) {
        return kIOReturnBadArgument;
    }
    *handler = nullptr;

    if (fLock) {
        LockGuard lock(fLock);
        if (fStopping) {
            return kIOReturnNotReady;
        }
    } else if (fStopping) {
        return kIOReturnNotReady;
    }

    if (type != kClientTypeDevice) {
        logUnsupportedClientOnce(type);
        return kIOReturnUnsupported;
    }

    auto *client = new NVDAccelUserClient;
    if (!client) {
        return kIOReturnNoMemory;
    }
    if (!client->initWithTask(owningTask, securityID, type, properties)) {
        client->release();
        return kIOReturnNoResources;
    }
    if (!client->attach(this)) {
        client->release();
        return kIOReturnNotAttached;
    }
    if (!client->start(this)) {
        client->detach(this);
        client->release();
        return kIOReturnNotOpen;
    }

    *handler = client;
    return kIOReturnSuccess;
}

void NVDAccel::fillDeviceConfig(NVDAccelDeviceConfigData *out) const {
    if (!out) {
        return;
    }
    bzero(out, sizeof(*out));
    out->vendor_flags = static_cast<uint32_t>(fVendorID);
    out->device_type = static_cast<uint32_t>(fDeviceID);
    out->total_texture_memory = fVramBytes;
    out->total_vram_bytes = fVramBytes;
    out->num_engines = 1;
    // Matches IOGraphicsAccelerator2::getMaxResourceSize() (3/4 VRAM, min 1 GiB).
    const uint64_t threeQuartersVram = (fVramBytes / 4ULL) * 3ULL;
    constexpr uint64_t kOneGiB = 1ULL << 30;
    constexpr uint64_t kFourGiB = 4ULL << 30;
    out->max_shared_memory_size = kFourGiB;
    out->max_resource_size =
        (threeQuartersVram > kOneGiB) ? threeQuartersVram : kOneGiB;
}

void NVDAccel::fillDeviceName(char *out, size_t outSize) const {
    if (!out || outSize == 0) {
        return;
    }
    strlcpy(out, kModelName, outSize);
    out[outSize - 1] = '\0';
}

uint64_t NVDAccel::nextGlobalObjectID() {
    LockGuard lock(fLock);
    return fNextObjectID++;
}

void NVDAccel::nextGIDGroup(NVDAccelDeviceGIDGroupData *out) {
    if (!out) {
        return;
    }
    LockGuard lock(fLock);
    out->start = fNextGidBase;
    out->end = fNextGidBase + kGidGroupStride;
    fNextGidBase = out->end;
}

// ---------------------------------------------------------------------------
// NVDAccelUserClient (type = 5, IOAccelDevice2 info queries)
// ---------------------------------------------------------------------------

const IOExternalMethodDispatch
    NVDAccelUserClient::sDeviceMethods[NVDAccelUserClient::kDeviceMethodCount] = {
        // [0] get_config: 0 scalar in, 0 struct in, 0 scalar out, 64B struct out
        {&NVDAccelUserClient::sGetConfig, 0, 0, 0,
         sizeof(NVDAccelDeviceConfigData)},
        // [1] get_name: 0 scalar in, 0 struct in, 0 scalar out, 64B struct out
        {&NVDAccelUserClient::sGetName, 0, 0, 0, 64},
        // [2] get_event_machine: 0 scalar in, 0 struct in, 0 scalar out, 600B struct out
        {&NVDAccelUserClient::sGetEventMachine, 0, 0, 0, 600},
        // [3] get_surface_info: 1 scalar in, 0 struct in, 0 scalar out, 24B struct out
        {&NVDAccelUserClient::sGetSurfaceInfo, 1, 0, 0, 24},
        // [4] set_stereo: 2 scalar in, 0 struct in, 0 scalar out, 0 struct out
        {&NVDAccelUserClient::sSetStereo, 2, 0, 0, 0},
        // [5] get_next_global_object_id: 0 scalar in, 0 struct in, 0 scalar out, 8B struct out
        {&NVDAccelUserClient::sGetNextGlobalObjectID, 0, 0, 0,
         sizeof(uint64_t)},
        // [6] get_current_trace_filter: 0 scalar in, 0 struct in, 0 scalar out, 8B struct out
        {&NVDAccelUserClient::sGetCurrentTraceFilter, 0, 0, 0,
         sizeof(uint64_t)},
        // [7] get_device_info: 0 scalar in, 0 struct in, 0 scalar out, 24B struct out
        {&NVDAccelUserClient::sGetDeviceInfo, 0, 0, 0,
         sizeof(NVDAccelDeviceInfoReturnData)},
        // [8] get_next_gid_group: 0 scalar in, 0 struct in, 0 scalar out, 16B struct out
        {&NVDAccelUserClient::sGetNextGIDGroup, 0, 0, 0,
         sizeof(NVDAccelDeviceGIDGroupData)},
        // [9] set_api_property: 0 scalar in, 16B struct in, 0 scalar out, 0 struct out
        {&NVDAccelUserClient::sSetApiProperty, 0, 16, 0, 0},
};

bool NVDAccelUserClient::initWithTask(task_t task, void *securityID,
                                      UInt32 type, OSDictionary *properties) {
    if (!task || type != NVDAccel::kClientTypeDevice ||
        !IOUserClient::initWithTask(task, securityID, type, properties)) {
        return false;
    }
    if (!setProperty(kIOUserClientDefaultLockingKey, true) ||
        !setProperty(kIOUserClientDefaultLockingSingleThreadExternalMethodKey,
                     true)) {
        return false;
    }
    task_reference(task);
    fOwningTask = task;
    fOwner = nullptr;
    fNextClient = nullptr;
    fClosed = false;
    fClientTraceObjectID = 0;
    bzero(fApiProperty, sizeof(fApiProperty));
    return true;
}

bool NVDAccelUserClient::start(IOService *provider) {
    auto *owner = OSDynamicCast(NVDAccel, provider);
    if (!owner || !IOUserClient::start(provider)) {
        return false;
    }

    bool attached = false;
    {
        LockGuard lock(owner->fLock);
        if (!owner->fStopping) {
            owner->retain();
            fOwner = owner;
            fNextClient = owner->fClients;
            owner->fClients = this;
            attached = true;
        }
    }
    if (!attached) {
        IOUserClient::stop(provider);
        return false;
    }

    fClientTraceObjectID = owner->nextGlobalObjectID();
    return true;
}

void NVDAccelUserClient::stop(IOService *provider) {
    if (fOwner) {
        LockGuard lock(fOwner->fLock);
        closeLocked();
        for (auto **entry = &fOwner->fClients; *entry;
             entry = &(*entry)->fNextClient) {
            if (*entry == this) {
                *entry = fNextClient;
                fNextClient = nullptr;
                break;
            }
        }
    }
    IOUserClient::stop(provider);
}

void NVDAccelUserClient::free() {
    if (fOwningTask) {
        task_deallocate(fOwningTask);
        fOwningTask = nullptr;
    }
    if (fOwner) {
        fOwner->release();
        fOwner = nullptr;
    }
    IOUserClient::free();
}

IOService *NVDAccelUserClient::getService() {
    return fOwner;
}

void NVDAccelUserClient::closeLocked() {
    fClosed = true;
}

IOReturn NVDAccelUserClient::clientClose() {
    if (fOwner) {
        LockGuard lock(fOwner->fLock);
        closeLocked();
    } else {
        fClosed = true;
    }
    terminate();
    return kIOReturnSuccess;
}

IOReturn NVDAccelUserClient::externalMethod(uint32_t selector,
                                            IOExternalMethodArguments *args,
                                            IOExternalMethodDispatch *,
                                            OSObject *, void *) {
    if (!fOwner || current_task() != fOwningTask) {
        return kIOReturnNotPermitted;
    }
    if (!args) {
        return kIOReturnBadArgument;
    }
    {
        LockGuard lock(fOwner->fLock);
        if (fClosed || fOwner->fStopping) {
            return kIOReturnNotOpen;
        }
    }
    if (selector >= kDeviceMethodCount) {
        return kIOReturnUnsupported;
    }

    return IOUserClient::externalMethod(
        selector, args,
        const_cast<IOExternalMethodDispatch *>(&sDeviceMethods[selector]), this,
        nullptr);
}

IOReturn NVDAccelUserClient::sGetConfig(OSObject *target, void *,
                                        IOExternalMethodArguments *args) {
    auto *self = OSDynamicCast(NVDAccelUserClient, target);
    if (!self || !self->fOwner) {
        return kIOReturnNotOpen;
    }
    NVDAccelDeviceConfigData cfg;
    self->fOwner->fillDeviceConfig(&cfg);
    return writeStructOut(args, &cfg, sizeof(cfg));
}

IOReturn NVDAccelUserClient::sGetName(OSObject *target, void *,
                                      IOExternalMethodArguments *args) {
    auto *self = OSDynamicCast(NVDAccelUserClient, target);
    if (!self || !self->fOwner) {
        return kIOReturnNotOpen;
    }
    char name[64];
    bzero(name, sizeof(name));
    self->fOwner->fillDeviceName(name, sizeof(name));
    return writeStructOut(args, name, sizeof(name));
}

IOReturn NVDAccelUserClient::sGetEventMachine(OSObject *, void *,
                                              IOExternalMethodArguments *) {
    // Stage 2: shared stamp memory / IOAccelEventMachine2 backing.
    return kIOReturnUnsupported;
}

IOReturn NVDAccelUserClient::sGetSurfaceInfo(OSObject *, void *,
                                             IOExternalMethodArguments *) {
    // Stage 2: IOSurface / IOAccelSurface info query.
    return kIOReturnUnsupported;
}

IOReturn NVDAccelUserClient::sSetStereo(OSObject *, void *,
                                        IOExternalMethodArguments *) {
    // Matches IOAccelDevice2::set_stereo in IOAcceleratorFamily2.
    return kIOReturnUnsupported;
}

IOReturn NVDAccelUserClient::sGetNextGlobalObjectID(
    OSObject *target, void *, IOExternalMethodArguments *args) {
    auto *self = OSDynamicCast(NVDAccelUserClient, target);
    if (!self || !self->fOwner) {
        return kIOReturnNotOpen;
    }
    const uint64_t nextId = self->fOwner->nextGlobalObjectID();
    return writeStructOut(args, &nextId, sizeof(nextId));
}

IOReturn NVDAccelUserClient::sGetCurrentTraceFilter(
    OSObject *, void *, IOExternalMethodArguments *args) {
    const uint64_t filter = 0;
    return writeStructOut(args, &filter, sizeof(filter));
}

IOReturn NVDAccelUserClient::sGetDeviceInfo(OSObject *target, void *,
                                            IOExternalMethodArguments *args) {
    auto *self = OSDynamicCast(NVDAccelUserClient, target);
    if (!self || !self->fOwner) {
        return kIOReturnNotOpen;
    }
    NVDAccelDeviceInfoReturnData info;
    bzero(&info, sizeof(info));
    info.global_trace_object_id = self->fClientTraceObjectID;
    info.comm_page_address = 0;
    info.comm_page_size = 0;
    return writeStructOut(args, &info, sizeof(info));
}

IOReturn NVDAccelUserClient::sGetNextGIDGroup(OSObject *target, void *,
                                             IOExternalMethodArguments *args) {
    auto *self = OSDynamicCast(NVDAccelUserClient, target);
    if (!self || !self->fOwner) {
        return kIOReturnNotOpen;
    }
    NVDAccelDeviceGIDGroupData group;
    self->fOwner->nextGIDGroup(&group);
    return writeStructOut(args, &group, sizeof(group));
}

IOReturn NVDAccelUserClient::sSetApiProperty(OSObject *target, void *,
                                             IOExternalMethodArguments *args) {
    auto *self = OSDynamicCast(NVDAccelUserClient, target);
    if (!self) {
        return kIOReturnNotOpen;
    }
    char prop[16];
    const IOReturn rc = readStructIn(args, prop, sizeof(prop));
    if (rc != kIOReturnSuccess) {
        return rc;
    }
    bcopy(prop, self->fApiProperty, sizeof(prop));
    self->fApiProperty[sizeof(prop)] = '\0';
    return kIOReturnSuccess;
}
