// SPDX-License-Identifier: MIT
// Include after the NVDAccel2 declaration. All family offsets and options
// below are measured on 25G342. See docs/IOACCEL2-MAP.md.
#include "NVDMemoryMap.hpp"
#if defined(KERNEL)
#include <IOKit/IOMemoryDescriptor.h>
#include <mach/vm_param.h>
#endif

OSDefineMetaClassAndStructors(NVDAccel2SysMemory, IOAccelSysMemory)

OSDefineMetaClassAndStructors(NVDAccel2MemoryMap, IOAccelMemoryMap)

namespace {

// IOAccelResource2::initialize, updateReadWriteBits and map on 25G342.
// A write-only mapping cannot be enforced by the current NVDCore bridge.
constexpr unsigned int kMapRead = 1;
constexpr unsigned int kMapWrite = 2;
constexpr unsigned int kMapAccess = kMapRead | kMapWrite;
// IOAccelMemory::createMappingInTaskAtAddressLength consumes these bits
// for eager allocation and matching. Options 0x10 and 0x20 can bypass PTEs.
constexpr unsigned int kMapCompareOptions = 8;
constexpr unsigned int kMapSupported = kMapAccess | 4 | kMapCompareOptions;

bool supportedMapOptions(unsigned int options)
{
    return (options & kMapRead) && !(options & ~kMapSupported);
}

// SystemKC IOAccelTask::init stores the accelerator and the first range
// allocator at +0x10 and +0x168. IOAccelTask::allocate has no null check.
bool hasTaskAllocator(const IOAccelTask *task, const IOGraphicsAccelerator2 *accelerator)
{
    const auto *storage = reinterpret_cast<const unsigned char *>(task);
    IOGraphicsAccelerator2 *owner;
    IORangeAllocator *allocator;
    __builtin_memcpy(&owner, storage + 0x10, sizeof(owner));
    __builtin_memcpy(&allocator, storage + 0x168, sizeof(allocator));
    return owner == accelerator && allocator;
}

IOService *copyMapCore(IOService *accelerator)
{
    auto *pci = accelerator->getProvider();
    auto *children = pci ? pci->getChildIterator(gIOServicePlane) : nullptr;
    if (!children) return nullptr;
    IOService *core = nullptr;
    while (auto *entry = children->getNextObject()) {
        auto *service = OSDynamicCast(IOService, entry);
        if (service && service->metaCast("NVDCore") && !service->isInactive()) {
            service->retain();
            core = service;
            break;
        }
    }
    children->release();
    return core;
}

} // namespace

IOAccelMemoryMap *NVDAccel2SysMemory::createMappingInTaskAtAddressLength(
    IOAccelTask *task, unsigned int options, unsigned long long address, unsigned long long length)
{
    // IOAccelMemory::createMappingInTaskAtAddressLength at 0x14b67355
    // skips matchOptionBits unless bit 3 is set. Reject fixed addresses
    // before lookup, since a cached map also bypasses the reservation hook.
    if (!task || address || length || !supportedMapOptions(options)) return nullptr;
    return IOAccelMemory::createMappingInTaskAtAddressLength(
        task, options | kMapCompareOptions, 0, 0);
}

bool NVDAccel2MemoryMap::init(IOGraphicsAccelerator2 *accelerator, IOAccelTask *task,
                              IOAccelMemory *memory, unsigned int options)
{
    // The family retains memory, registers the map, and owns failure cleanup.
    // Preserve the IOAccelTask supplied by createMemoryMap, never current_task().
    if (!accelerator || !task || !memory || !supportedMapOptions(options) ||
        !hasTaskAllocator(task, accelerator) ||
        !IOAccelMemoryMap::init(accelerator, task, memory, options)) {
        return false;
    }
    system_ = OSDynamicCast(IOAccelSysMemory, memory);
    if (!system_ || rangeIndex() != 0) return false;
    request_ = {accelerator, task, system_->memoryDescriptor(), 0, system_->getLength(),
                0, !(options & kMapWrite), 0};
    if (!validBacking()) return false;
    core_ = copyMapCore(accelerator);
    return core_ != nullptr;
}

bool NVDAccel2MemoryMap::validBacking() const
{
    auto *descriptor = request_.memory;
    if (!descriptor || system_->memoryDescriptor() != descriptor || !request_.length ||
        request_.length > kNVDAccelMaxMapBytes || request_.length % PAGE_SIZE ||
        request_.length != system_->getLength() || request_.length != descriptor->getLength()) {
        return false;
    }
    // SDK IOMemoryDescriptor.h: Out enables device reads, In device writes.
    const auto needed = request_.readOnly ? kIODirectionOut : kIODirectionInOut;
    return (descriptor->getDirection() & needed) == needed;
}

bool NVDAccel2MemoryMap::validAddress(uint64_t address) const
{
    return !(address % PAGE_SIZE) && address >= kNVDAccelVAStart &&
           address - kNVDAccelVAStart <= kNVDAccelVABytes - request_.length;
}

bool NVDAccel2MemoryMap::matchOptionBits(unsigned int options)
{
    return !failed_ && supportedMapOptions(options) &&
           request_.readOnly == !(options & kMapWrite);
}

bool NVDAccel2MemoryMap::allocGPUVirtualAddress()
{
    // Let the family manage the map lists and release the range. Do not
    // publish PTEs here: IOAccelMemoryMap::prepare wires the memory later.
    if (failed_ || rangeIndex() != 0 || !validBacking() ||
        !IOAccelMemoryMap::allocGPUVirtualAddress()) return false;
    if (validAddress(getGPUVirtualAddress())) return true;
    IOAccelMemoryMap::freeGPUVirtualAddress();
    return false;
}

bool NVDAccel2MemoryMap::prepare()
{
    if (failed_ || !core_ || core_->isInactive() || !validBacking() ||
        !validAddress(getGPUVirtualAddress()) || !IOAccelMemoryMap::prepare()) return false;
    // The family's update callback cannot signal an error. Balance the
    // prepare count here if it saw an invalidated or changed mapping.
    if (failed_ || !request_.token || request_.address != getGPUVirtualAddress()) {
        IOAccelMemoryMap::complete();
        return false;
    }
    return true;
}

bool NVDAccel2MemoryMap::commitIntoGPUPageTable()
{
    const auto address = getGPUVirtualAddress();
    if (failed_ || request_.token || !core_ || core_->isInactive() ||
        !validBacking() || !validAddress(address)) return false;
    request_.address = address;
    const auto status = core_->callPlatformFunction(kNVDMapAccelMemory, false, &request_,
                                                    nullptr, nullptr, nullptr);
    if (status != kIOReturnSuccess || !request_.token || request_.address != address) {
        releaseFromGPUPageTable();
        return false;
    }
    return true;
}

void NVDAccel2MemoryMap::updateGPUPageTable()
{
    // A matching descriptor stays pinned by NVDCore. There is no migration
    // or permission upgrade in place. Reject changed backing in prepare().
    if (!request_.token || request_.address != getGPUVirtualAddress() || !validBacking()) {
        failed_ = true;
    }
}

void NVDAccel2MemoryMap::releaseFromGPUPageTable()
{
    if (!request_.token) return;
    // A valid token is consumed even on invalidation failure. NVDCore then
    // quarantines the DMA backing until it can confirm root teardown.
    const auto status = core_->callPlatformFunction(kNVDUnmapAccelMemory, false, &request_,
                                                    nullptr, nullptr, nullptr);
    request_.token = 0;
    request_.address = 0;
    if (status != kIOReturnSuccess) failed_ = true;
}

void NVDAccel2MemoryMap::free()
{
    releaseFromGPUPageTable();
    if (core_) core_->release();
    IOAccelMemoryMap::free();
}
