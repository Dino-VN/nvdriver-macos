#include "NVDUserClient.hpp"
#include "nvd_xnu_hal.h"
#include "NVDCore.hpp"
#include "NVDQueueBridge.hpp"
#include "nvd_rust.h"
#include <libkern/c++/OSSymbol.h>

#include <IOKit/IOBufferMemoryDescriptor.h>
#include <IOKit/IOKitKeys.h>
#include <IOKit/IOLib.h>
#include <IOKit/IOSharedDataQueue.h>
#include <IOKit/IOSubMemoryDescriptor.h>
#include <kern/task.h>
#include <kern/task_ref.h>
#include <mach/vm_param.h>

// A subdescriptor normally delegates mapping to its parent and can reuse a
// compatible mapping. Each cookie instead owns one mapping for revocation
// even if another cookie or object refers to the same backing pages.
class NVDClientMemory : public IOSubMemoryDescriptor {
    OSDeclareDefaultStructors(NVDClientMemory)

public:
    bool initForTask(task_t task, IOMemoryDescriptor *backing, IOByteCount offset,
                     IOByteCount length);
    IOMemoryMap *makeMapping(IOMemoryDescriptor *owner, task_t task, IOVirtualAddress address,
                             IOOptionBits options, IOByteCount offset, IOByteCount length) override;
    void revoke(IOUserClient *client);

private:
    void free() override;
    // makeMapping delegates to the backing descriptor. These base hooks
    // aren't used for subranges and aren't exported by the public KPI.
    IOReturn doMap(vm_map_t, IOVirtualAddress *, IOOptionBits, IOByteCount, IOByteCount) override {
        return kIOReturnUnsupported;
    }
    IOReturn doUnmap(vm_map_t, IOVirtualAddress, IOByteCount) override {
        return kIOReturnUnsupported;
    }

    IOLock *fMapLock = nullptr;
    task_t fTask = nullptr;
    IOMemoryMap *fMap = nullptr;
    bool fRevoked = false;
};

OSDefineMetaClassAndStructors(NVDClientMemory, IOSubMemoryDescriptor)
OSDefineMetaClassAndStructors(NVDUserClient, IOUserClient)

namespace {

class LockGuard {
public:
    explicit LockGuard(IOLock *lock) : fLock(lock) { IOLockLock(fLock); }
    ~LockGuard() { IOLockUnlock(fLock); }

private:
    IOLock *fLock;
};

class Scratch {
public:
    explicit Scratch(size_t size) : fSize(size), fBytes(size ? IOMallocZero(size) : nullptr) {}
    ~Scratch() {
        if (fBytes) {
            IOFree(fBytes, fSize);
        }
    }
    bool valid() const { return !fSize || fBytes; }
    void *bytes() const { return fBytes; }

private:
    size_t fSize;
    void *fBytes;
};

class PreparedMemory {
public:
    ~PreparedMemory() {
        if (fMemory) {
            fMemory->complete();
        }
    }
    bool prepare(IOMemoryDescriptor *memory) {
        if (!memory || memory->prepare() != kIOReturnSuccess) {
            return false;
        }
        fMemory = memory;
        return true;
    }
    bool read(void *bytes, size_t size) const {
        return fMemory->readBytes(0, bytes, size) == size;
    }
    bool write(const void *bytes, size_t size) const {
        return fMemory->writeBytes(0, bytes, size) == size;
    }

private:
    IOMemoryDescriptor *fMemory = nullptr;
};

IOReturn callResult(uint32_t error) {
    switch (error) {
        case NVD_UC_OK:
            return kIOReturnSuccess;
        case NVD_UC_UNSUPPORTED:
            return kIOReturnUnsupported;
        case NVD_UC_NO_SPACE:
            return kIOReturnNoSpace;
        default:
            return kIOReturnBadArgument;
    }
}

} // namespace

bool NVDClientMemory::initForTask(task_t task, IOMemoryDescriptor *backing,
                                  IOByteCount offset, IOByteCount length) {
    if (!IOSubMemoryDescriptor::initSubRange(backing, offset, length, kIODirectionInOut)) {
        return false;
    }
    fTask = task;
    fMapLock = IOLockAlloc();
    return fMapLock != nullptr;
}

IOMemoryMap *NVDClientMemory::makeMapping(IOMemoryDescriptor *owner, task_t task,
                                         IOVirtualAddress address, IOOptionBits options,
                                         IOByteCount offset, IOByteCount length) {
    // XNU IOMemoryDescriptor.cpp: createMappingInTask supplies an owned,
    // initialized IOMemoryMap in the address argument on LP64.
    auto *candidate = reinterpret_cast<IOMemoryMap *>(address);
    IOMemoryMap *unmap = nullptr;
    {
        LockGuard lock(fMapLock);
        if (!fRevoked && task == fTask) {
            if (options & kIOMapReference) {
                if (fMap && candidate->getAddress() == fMap->getAddress()) {
                    unmap = fMap;
                    fMap = nullptr;
                }
            } else if (!fMap && (options & kIOMapCacheMask) == kIOMapDefaultCache) {
                auto *map = IOSubMemoryDescriptor::makeMapping(
                    owner, task, address, options | kIOMapUnique, offset, length);
                if (map) {
                    map->retain();
                    fMap = map;
                }
                return map;
            }
        }
    }
    candidate->release();
    if (unmap) {
        unmap->unmap();
    }
    return unmap;
}

void NVDClientMemory::revoke(IOUserClient *client) {
    IOMemoryMap *map;
    {
        LockGuard lock(fMapLock);
        fRevoked = true;
        map = fMap;
        fMap = nullptr;
    }
    if (map) {
        map->unmap();
        if (client) {
            // XNU indexes its references by backing descriptor. Other live
            // cookies sharing that backing retain their own maps and still
            // service IOConnectUnmapMemory64 by address in makeMapping().
            while (auto *record = client->removeMappingForDescriptor(map->getMemoryDescriptor())) {
                record->release();
            }
        }
        map->release();
    }
}

void NVDClientMemory::free() {
    if (fMapLock) {
        revoke(nullptr);
        IOLockFree(fMapLock);
    }
    IOSubMemoryDescriptor::free();
}

bool NVDUserClient::initWithTask(task_t task, void *securityID, UInt32 type,
                                 OSDictionary *properties) {
    if (!task || type != 0 || !IOUserClient::initWithTask(task, securityID, type, properties)) {
        return false;
    }
    if (!setProperty(kIOUserClientDefaultLockingKey, true) ||
        !setProperty(kIOUserClientDefaultLockingSingleThreadExternalMethodKey, true)) {
        return false;
    }
    task_reference(task);
    fOwningTask = task;
    fClient = nvd_rust_uc_create(this);
    return fClient != nullptr;
}

bool NVDUserClient::start(IOService *provider) {
    auto *owner = OSDynamicCast(NVDCore, provider);
    if (!owner || !IOUserClient::start(provider)) {
        return false;
    }
    {
        LockGuard lock(owner->fLock);
        if (!owner->fStopping) {
            owner->retain();
            fOwner = owner;
            fNextClient = owner->fClients;
            owner->fClients = this;
            return true;
        }
    }
    IOUserClient::stop(provider);
    return false;
}

void NVDUserClient::stop(IOService *provider) {
    if (fOwner) {
        LockGuard lock(fOwner->fLock);
        closeLocked();
        for (auto **entry = &fOwner->fClients; *entry; entry = &(*entry)->fNextClient) {
            if (*entry == this) {
                *entry = fNextClient;
                fNextClient = nullptr;
                break;
            }
        }
    }
    IOUserClient::stop(provider);
}

void NVDUserClient::free() {
    // For failure paths before start. Published connections close in stop().
    nvd_rust_uc_close(fClient, nullptr);
    if (fOwningTask) {
        task_deallocate(fOwningTask);
    }
    if (fOwner) {
        fOwner->release();
    }
    IOUserClient::free();
}

IOService *NVDUserClient::getService() {
    return fOwner;
}

void NVDUserClient::closeLocked() {
    nvd_rust_uc_close(fClient, fOwner ? fOwner->fSession : nullptr);
    fClient = nullptr;
    if (fEventMapping) {
        fEventMapping->revoke(mappingOwner());
        fEventMapping->release();
        fEventMapping = nullptr;
    }
    if (fEventQueue) {
        fEventQueue->setNotificationPort(MACH_PORT_NULL);
        fEventQueue->release();
        fEventQueue = nullptr;
    }
    if (fNotificationPort) {
        releaseNotificationPort(fNotificationPort);
        fNotificationPort = MACH_PORT_NULL;
    }
}

IOReturn NVDUserClient::clientClose() {
    if (fOwner) {
        LockGuard lock(fOwner->fLock);
        closeLocked();
    }
    terminate();
    return kIOReturnSuccess;
}

IOReturn NVDUserClient::callPlatformFunction(const OSSymbol *name, bool wait,
                                             void *p1, void *p2, void *p3, void *p4) {
    if (!name || !name->isEqualTo(kNVDImportQueueSurface)) {
        return IOUserClient::callPlatformFunction(name, wait, p1, p2, p3, p4);
    }
    if (!fOwner || !fMappingOwner || current_task() != fOwningTask) {
        return kIOReturnNotPermitted;
    }
    auto *request = static_cast<const NVDQueueSurfaceImport *>(p1);
    if (!request || !request->client || !request->device || !request->memory ||
        !request->descriptor || !request->surface || !request->caller ||
        !request->bytes || request->bytes > kNVDAccelMaxMapBytes || request->bytes % PAGE_SIZE) {
        return kIOReturnBadArgument;
    }
    LockGuard lock(fOwner->fLock);
    if (!fClient || fOwner->fStopping || fOwner->fLevel != 9 || !fOwner->fSession ||
        !nvd_rust_metal_ready(fOwner->fSession)) {
        return kIOReturnNotReady;
    }
    void *dma = nvd_xnu_dma_import(fOwner->fPciDevice, request->descriptor, request->bytes,
                                   false, request->surface, request->caller);
    if (!dma) return kIOReturnNotPermitted;
    // Rust consumes the pin on every return path.
    return callResult(nvd_rust_uc_import_surface(fClient, request->client, request->device,
                                                 request->memory, dma, request->bytes));
}

IOReturn NVDUserClient::externalMethod(uint32_t selector, IOExternalMethodArguments *args,
                                       IOExternalMethodDispatch *, OSObject *, void *) {
    if (!fOwner || current_task() != fOwningTask) {
        return kIOReturnNotPermitted;
    }
    if (!args || args->asyncWakePort || args->asyncReferenceCount || args->structureVariableOutputData) {
        return kIOReturnBadArgument;
    }

    // Selector 14 (StageFirmware): privileged root-only firmware upload fallback
    // when macOS AuxKC restricted lookup table blocks OSKextRequestResource.
    // scalarInput: [totalSize, offset, requestedLevel (optional, 0 = use boot-arg/9)]
    // structureInput / structureInputDescriptor: firmware chunk bytes (up to 4 MiB per call).
    if (selector == 14) {
        if (clientHasPrivilege(fOwningTask, kIOClientPrivilegeAdministrator) != kIOReturnSuccess) {
            return kIOReturnNotPrivileged;
        }
        if (args->scalarInputCount < 2 || args->scalarInputCount > 3 ||
            args->scalarOutputCount > 0 || args->structureOutputSize > 0 ||
            args->structureOutputDescriptor) {
            return kIOReturnBadArgument;
        }
        constexpr size_t kMaxChunkBytes = 4U << 20;
        const uint64_t total64 = args->scalarInput[0];
        const uint64_t offset64 = args->scalarInput[1];
        const uint64_t level64 = (args->scalarInputCount >= 3) ? args->scalarInput[2] : 0;
        if (total64 == 0 || total64 > UINT32_MAX || offset64 > total64 || level64 > 9) {
            return kIOReturnBadArgument;
        }

        auto *chunkDesc = args->structureInputDescriptor;
        const size_t chunkLen = chunkDesc ? chunkDesc->getLength() : args->structureInputSize;
        if (chunkLen == 0 || chunkLen > kMaxChunkBytes ||
            (chunkDesc && args->structureInputSize) ||
            (!chunkDesc && !args->structureInput)) {
            return kIOReturnBadArgument;
        }

        Scratch chunkCopy(chunkDesc ? chunkLen : 0);
        if (!chunkCopy.valid()) {
            return kIOReturnNoMemory;
        }
        const auto *chunkBytes = static_cast<const uint8_t *>(args->structureInput);
        if (chunkDesc) {
            PreparedMemory prepared;
            if (!prepared.prepare(chunkDesc) || !prepared.read(chunkCopy.bytes(), chunkLen)) {
                return kIOReturnVMError;
            }
            chunkBytes = static_cast<const uint8_t *>(chunkCopy.bytes());
        }
        return fOwner->stageFirmwareChunk(static_cast<uint32_t>(total64),
                                          static_cast<uint32_t>(offset64),
                                          chunkBytes,
                                          static_cast<uint32_t>(chunkLen),
                                          static_cast<uint32_t>(level64));
    }

    auto *inputDescriptor = args->structureInputDescriptor;
    auto *outputDescriptor = args->structureOutputDescriptor;
    const size_t inputBytes = inputDescriptor ? inputDescriptor->getLength() : args->structureInputSize;
    const size_t outputCapacity = outputDescriptor ? args->structureOutputDescriptorSize
                                                   : args->structureOutputSize;
    const size_t limit = nvd_rust_uc_inline_limit();
    if (inputBytes > limit || outputCapacity > limit ||
        (inputDescriptor && args->structureInputSize) ||
        (outputDescriptor && (args->structureOutputSize ||
                              outputCapacity > outputDescriptor->getLength())) ||
        (inputBytes && !inputDescriptor && !args->structureInput) ||
        (outputCapacity && !outputDescriptor && !args->structureOutput)) {
        return kIOReturnBadArgument;
    }

    Scratch inputCopy(inputDescriptor ? inputBytes : 0);
    if (!inputCopy.valid()) {
        return kIOReturnNoMemory;
    }
    auto *input = static_cast<const uint8_t *>(args->structureInput);
    if (inputDescriptor) {
        PreparedMemory prepared;
        if (!prepared.prepare(inputDescriptor) || !prepared.read(inputCopy.bytes(), inputBytes)) {
            return kIOReturnVMError;
        }
        input = static_cast<const uint8_t *>(inputCopy.bytes());
    }

    NvdUcLayout layout{};
    const auto plan = nvd_rust_uc_plan(selector, input, inputBytes, args->scalarInput,
                                      args->scalarInputCount, outputCapacity,
                                      args->scalarOutputCount, &layout);
    if (plan != NVD_UC_OK) {
        return callResult(plan);
    }

    Scratch outputCopy(outputDescriptor ? layout.response_bytes : 0);
    Scratch params(layout.params_bytes);
    if (!outputCopy.valid() || !params.valid()) {
        return kIOReturnNoMemory;
    }
    auto *output = static_cast<uint8_t *>(outputDescriptor ? outputCopy.bytes()
                                                           : args->structureOutput);
    OSSharedPtr<IOMemoryDescriptor> parameters;
    PreparedMemory preparedParams;
    if (layout.params_address) {
        const auto address = layout.params_address;
        if (address >= MACH_VM_MAX_ADDRESS || layout.params_bytes > MACH_VM_MAX_ADDRESS - address) {
            return kIOReturnBadArgument;
        }
        parameters.reset(IOMemoryDescriptor::withAddressRange(
            address, layout.params_bytes, kIODirectionInOut | kIOMemoryMapperNone, fOwningTask),
            OSNoRetain);
        if (!preparedParams.prepare(parameters.get()) ||
            !preparedParams.read(params.bytes(), layout.params_bytes)) {
            return kIOReturnVMError;
        }
    } else if (layout.params_bytes) {
        bcopy(input + layout.header_bytes, params.bytes(), layout.params_bytes);
    }

    PreparedMemory preparedOutput;
    if (outputDescriptor && !preparedOutput.prepare(outputDescriptor)) {
        return kIOReturnVMError;
    }
    if (layout.header_bytes) {
        bcopy(input, output, layout.header_bytes);
    }
    bool copyParams = false;
    uint32_t status;
    {
        LockGuard lock(fOwner->fLock);
        if (!fClient || fOwner->fStopping) {
            return kIOReturnNotOpen;
        }
        const size_t headerBytes = layout.header_bytes ? layout.header_bytes : layout.response_bytes;
        status = nvd_rust_uc_dispatch(fClient, fOwner->fInventory, fOwner->fSession,
                                      selector, output, headerBytes, params.bytes(),
                                      layout.params_bytes, args->scalarOutput,
                                      args->scalarOutputCount, &copyParams);
    }
    if (status != NVD_UC_OK) {
        return callResult(status);
    }

    if (layout.params_address) {
        if (copyParams && !preparedParams.write(params.bytes(), layout.params_bytes)) {
            return kIOReturnVMError;
        }
    } else if (layout.params_bytes) {
        const auto *bytes = copyParams ? params.bytes() : input + layout.header_bytes;
        bcopy(bytes, output + layout.header_bytes, layout.params_bytes);
    }
    if (outputDescriptor) {
        if (!preparedOutput.write(output, layout.response_bytes)) {
            return kIOReturnVMError;
        }
        args->structureOutputDescriptorSize = static_cast<uint32_t>(layout.response_bytes);
    } else {
        args->structureOutputSize = static_cast<uint32_t>(layout.response_bytes);
    }
    return kIOReturnSuccess;
}

NVDClientMemory *NVDUserClient::createMappingDescriptor(IOMemoryDescriptor *buffer,
                                                         IOByteCount offset, IOByteCount length) {
    auto *descriptor = new NVDClientMemory;
    if (descriptor && !descriptor->initForTask(fOwningTask, buffer, offset, length)) {
        descriptor->release();
        return nullptr;
    }
    return descriptor;
}

bool NVDUserClient::ensureEventQueueLocked() {
    if (fEventQueue) {
        return true;
    }
    auto *queue = IOSharedDataQueue::withCapacity(PAGE_SIZE);
    if (!queue) {
        return false;
    }
    auto *memory = queue->getMemoryDescriptor();
    if (memory) {
        fEventMapping = createMappingDescriptor(memory, 0, memory->getLength());
        memory->release();
    }
    if (!fEventMapping) {
        queue->release();
        return false;
    }
    fEventQueue = queue;
    return true;
}

IOReturn NVDUserClient::clientMemoryForType(UInt32 type, IOOptionBits *options,
                                            IOMemoryDescriptor **memory) {
    if (!options || !memory) {
        return kIOReturnBadArgument;
    }
    *options = 0;
    *memory = nullptr;
    if (!fOwner || current_task() != fOwningTask) {
        return kIOReturnNotPermitted;
    }
    LockGuard lock(fOwner->fLock);
    if (!fClient || fOwner->fStopping) {
        return kIOReturnNotOpen;
    }
    bool readOnly = false;
    IOMemoryDescriptor *descriptor = nullptr;
    switch (nvd_rust_uc_decode_cookie(type)) {
        case NVD_UC_MAP_SLOT:
            descriptor = static_cast<NVDClientMemory *>(nvd_rust_uc_mapping(fClient, type, &readOnly));
            break;
        case NVD_UC_EVENT_QUEUE:
            if (fMappingOwner) {
                return kIOReturnUnsupported;
            }
            if (!ensureEventQueueLocked()) {
                return kIOReturnNoMemory;
            }
            descriptor = fEventMapping;
            break;
        default:
            return kIOReturnBadArgument;
    }
    if (!descriptor) {
        return kIOReturnNotFound;
    }
    descriptor->retain();
    *memory = descriptor;
    *options = kIOMapDefaultCache | (readOnly ? kIOMapReadOnly : 0);
    if (nvd_rust_uc_mapping_cache(fClient, type) == 1) {
        *options = kIOMapInhibitCache | (readOnly ? kIOMapReadOnly : 0);
    } else if (nvd_rust_uc_mapping_cache(fClient, type) == 2) {
        *options = kIOMapWriteCombineCache | (readOnly ? kIOMapReadOnly : 0);
    }
    return kIOReturnSuccess;
}

IOReturn NVDUserClient::registerNotificationPort(mach_port_t port, UInt32 type,
                                                 io_user_reference_t) {
    IOReturn status = kIOReturnUnsupported;
    if (fOwner && current_task() == fOwningTask && nvd_rust_uc_is_event_notification(type)) {
        LockGuard lock(fOwner->fLock);
        if (!fClient || fOwner->fStopping) {
            status = kIOReturnNotOpen;
        } else if (ensureEventQueueLocked()) {
            fEventQueue->setNotificationPort(port);
            if (fNotificationPort) {
                releaseNotificationPort(fNotificationPort);
            }
            fNotificationPort = port;
            return kIOReturnSuccess;
        } else {
            status = kIOReturnNoMemory;
        }
    }
    if (port) {
        releaseNotificationPort(port);
    }
    return status;
}

void *NVDUserClient::allocateSystemDma(uint64_t bytes) {
    if (!fOwner || !fOwner->fPciDevice) {
        return nullptr;
    }
    NvdDmaInfo info = {};
    // GPU page tables map system buffers page-by-page, so scatter-gather
    // avoids failing multi-megabyte allocations on fragmented host RAM.
    return nvd_xnu_dma_alloc(fOwner->fPciDevice, bytes, PAGE_SIZE, true, &info) ? info.handle : nullptr;
}

void *nvd_xnu_uc_allocate_system(void *owner, uint64_t bytes) {
    return static_cast<NVDUserClient *>(owner)->allocateSystemDma(bytes);
}

void nvd_xnu_uc_retain_buffer(void *buffer) {
    nvd_xnu_dma_retain(buffer);
}

void nvd_xnu_uc_release_buffer(void *buffer) {
    nvd_xnu_dma_free(buffer);
}

void *nvd_xnu_uc_create_mapping(void *owner, void *buffer, uint64_t offset, uint64_t bytes) {
    return static_cast<NVDUserClient *>(owner)->createMappingDescriptor(
        static_cast<IOBufferMemoryDescriptor *>(nvd_xnu_dma_descriptor(buffer)), offset, bytes);
}

void nvd_xnu_uc_release_mapping(void *owner, void *memory) {
    auto *mapping = static_cast<NVDClientMemory *>(memory);
    mapping->revoke(static_cast<NVDUserClient *>(owner)->mappingOwner());
    mapping->release();
}

void *nvd_xnu_uc_map_physical(void *owner, uint64_t physical, uint64_t bytes) {
    // The Rust dispatcher validates the fixed doorbell region against BAR0.
    auto *backing = IODeviceMemory::withRange(physical, bytes);
    if (!backing) {
        return nullptr;
    }
    auto *mapping = static_cast<NVDUserClient *>(owner)->createMappingDescriptor(backing, 0, bytes);
    backing->release();
    return mapping;
}
