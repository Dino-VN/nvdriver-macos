#include "nvd_xnu_hal.h"
#include "NVDConsole.hpp"

#include <IOKit/IOBufferMemoryDescriptor.h>
#include <IOKit/IODeviceMemory.h>
#include <IOKit/IODMACommand.h>
#include <IOKit/IOLib.h>
#include <IOKit/IOLocks.h>
#include <IOKit/IOMapper.h>
#include <IOKit/IOPlatformExpert.h>
#include <IOKit/graphics/IOGraphicsTypes.h>
#include <IOKit/pci/IOPCIDevice.h>
#include <kern/clock.h>
#include <kern/task.h>
#include <libkern/c++/OSArray.h>
#include <libkern/c++/OSData.h>
#include <libkern/c++/OSDictionary.h>
#include <libkern/c++/OSIterator.h>
#include <mach/vm_param.h>
#include <sys/proc.h>
#include "NVDBackingPages.hpp"

namespace {

constexpr uint64_t kDmaLimit = 1ULL << 40; // ga10x_gsp.rs: setup_sysmem_flush (TU102).

IOPCIDevice *pciDevice(void *pci) {
    return static_cast<IOPCIDevice *>(pci);
}

IODeviceMemory *barMemory(IOPCIDevice *pci, uint8_t bar) {
    return pci->getDeviceMemoryWithRegister(kIOPCIConfigBaseAddress0 + bar * 4);
}

uint64_t barAddress(IOPCIDevice *pci, uint8_t bar) {
    auto *memory = barMemory(pci, bar);
    return memory ? memory->getPhysicalAddress() : 0;
}

template <typename T>
volatile T *barRegister(void *handle, uint64_t offset) {
    auto *map = static_cast<IOMemoryMap *>(handle);
    if (!map || offset % sizeof(T) || offset > map->getLength() ||
        sizeof(T) > map->getLength() - offset) {
        return nullptr;
    }
    return reinterpret_cast<volatile T *>(map->getVirtualAddress() + offset);
}

struct DmaMemory {
    IOMemoryDescriptor *descriptor;
    OSObject *lease;
    // Only our own buffers have a CPU alias. Imported descriptors are DMA-only.
    IOBufferMemoryDescriptor *buffer;
    IODMACommand *command;
    size_t bytes;
    bool prepared;
    bool quarantined;
    uint32_t references;
};

bool segmentAt(DmaMemory *memory, uint64_t offset, uint64_t *iova, uint64_t *bytes) {
    if (offset >= memory->bytes) {
        return false;
    }
    IODMACommand::Segment64 segment = {};
    UInt32 count = 1;
    UInt64 next = offset;
    const auto result = memory->command->gen64IOVMSegments(&next, &segment, &count);
    if (result != kIOReturnSuccess || count != 1 || !segment.fIOVMAddr ||
        !segment.fLength || segment.fLength > memory->bytes - offset ||
        segment.fIOVMAddr >= kDmaLimit || segment.fLength > kDmaLimit - segment.fIOVMAddr) {
        return false;
    }
    *iova = segment.fIOVMAddr;
    *bytes = segment.fLength;
    return true;
}

volatile uint32_t *dmaWord(DmaMemory *memory, uint64_t offset) {
    if (!memory->buffer || offset % sizeof(uint32_t) || offset > memory->bytes ||
        sizeof(uint32_t) > memory->bytes - offset) {
        return nullptr;
    }
    auto *cpu = static_cast<uint8_t *>(memory->buffer->getBytesNoCopy());
    return reinterpret_cast<volatile uint32_t *>(cpu + offset);
}

bool prepareCommand(IOPCIDevice *device, DmaMemory *memory, size_t alignment) {
    // Use the PCI provider's mapper where published. A null mapper selects the
    // system mapper in IODMACommand (XNU IODMACommand::initWithSpecification).
    auto *mapper = IOMapper::copyMapperForDevice(device);
    // XNU IOMapper::copyMapperForDeviceWithIndex looks up iommu-parent.
    if (!mapper && device->getProperty("iommu-parent")) {
        return false;
    }
    // Cursor mode prevents bounce buffers, which cannot back live shared rings.
    auto mapping = static_cast<IODMACommand::MappingOptions>(
        IODMACommand::kMapped | IODMACommand::kIterateOnly);
    memory->command = IODMACommand::withSpecification(
        kIODMACommandOutputHost64, 40, 0, mapping, memory->bytes,
        static_cast<UInt32>(alignment), mapper);
    if (mapper) {
        mapper->release();
    }
    return memory->command &&
        memory->command->setMemoryDescriptor(memory->descriptor) == kIOReturnSuccess;
}

} // namespace

uint8_t nvd_xnu_config_read8(void *pci, uint32_t offset) {
    return pciDevice(pci)->configRead8(IOByteCount(offset));
}

uint16_t nvd_xnu_config_read16(void *pci, uint32_t offset) {
    return pciDevice(pci)->configRead16(IOByteCount(offset));
}

uint32_t nvd_xnu_config_read32(void *pci, uint32_t offset) {
    return pciDevice(pci)->configRead32(IOByteCount(offset));
}

void nvd_xnu_config_write8(void *pci, uint32_t offset, uint8_t value) {
    pciDevice(pci)->configWrite8(IOByteCount(offset), value);
}

void nvd_xnu_config_write16(void *pci, uint32_t offset, uint16_t value) {
    pciDevice(pci)->configWrite16(IOByteCount(offset), value);
}

void nvd_xnu_config_write32(void *pci, uint32_t offset, uint32_t value) {
    pciDevice(pci)->configWrite32(IOByteCount(offset), value);
}

bool nvd_xnu_memory_enable(void *pci, bool enable) {
    pciDevice(pci)->setMemoryEnable(enable);
    const auto command = nvd_xnu_config_read16(pci, kIOPCIConfigCommand);
    return command != UINT16_MAX && bool(command & kIOPCICommandMemorySpace) == enable;
}

bool nvd_xnu_bus_master(void *pci, bool enable) {
    pciDevice(pci)->setBusMasterEnable(enable);
    const auto command = nvd_xnu_config_read16(pci, kIOPCIConfigCommand);
    return command != UINT16_MAX && bool(command & kIOPCICommandBusLead) == enable;
}

void nvd_xnu_pci_info(void *pci, NvdPciInfo *info) {
    auto *device = pciDevice(pci);
    *info = {};
    if (auto *bar = barMemory(device, 0)) {
        info->bar0 = bar->getPhysicalAddress();
        info->bar0_size = bar->getLength();
    }
    if (auto *bar = barMemory(device, 1)) {
        info->bar1 = bar->getPhysicalAddress();
        info->bar1_size = bar->getLength();
    }
    info->bar3 = barAddress(device, 3);
    // TU106 target uses PCI segment 0. IOPCIDevice supplies bus and slot.
    info->bdf = (uint64_t(device->getBusNumber()) << 8) | device->getDeviceNumber();
    info->function = device->getFunctionNumber();
    // PCI Local Bus Specification, Type 0 Configuration Space Header.
    info->interrupt_line = device->configRead8(0x3c);
    info->page_size = PAGE_SIZE;
    info->max_user_va = MACH_VM_MAX_ADDRESS;

    // PCI Express Base Specification, PCIe capability register layout.
    constexpr uint32_t kDeviceCapabilities = 0x04;
    constexpr uint32_t kLinkCapabilities = 0x0c;
    constexpr uint32_t kFunctionLevelReset = 1U << 28;
    UInt8 cap;
    if (device->findPCICapability(kIOPCIPCIExpressCapability, &cap) && cap) {
        info->link_cap = nvd_xnu_config_read32(device, cap + kLinkCapabilities);
        info->flr_supported = bool(nvd_xnu_config_read32(device, cap + kDeviceCapabilities)
                                   & kFunctionLevelReset);
    }
    auto *bridge = OSDynamicCast(IOPCIDevice, device->getParentEntry(gIOServicePlane));
    info->behind_bridge = bridge != nullptr;
    if (bridge && bridge->findPCICapability(kIOPCIPCIExpressCapability, &cap) && cap) {
        // Bit 7 tags a valid capability, bits 1:0 report L1/L0s support.
        const auto upstream = nvd_xnu_config_read32(bridge, cap + kLinkCapabilities);
        if (upstream != UINT32_MAX) {
            info->upstream_aspm = 0x80 | ((upstream >> 10) & 3);
        }
    }
}

static bool platformConsoleInfo(IOPCIDevice *device, NvdBootConsole *info) {
    // Stage 2 calls this between GSP takeover and BAR1 validation. IOLog
    // can draw on that same aperture while its mapping is unavailable.
    auto *platform = device->getPlatform();
    auto *bar1 = barMemory(device, 1);
    PE_Video video = {};
    // IOPlatformExpert.h: getConsoleInfo reports the EFI console geometry.
    // As in NVDFramebuffer, verify that the surface belongs to this BAR1.
    const IOReturn ret = platform ? platform->getConsoleInfo(&video) : kIOReturnNoDevice;
    video.v_baseAddr = nvdConsolePhysicalBase(video.v_baseAddr);

    if (!platform || !bar1 || ret != kIOReturnSuccess ||
        !video.v_baseAddr || !video.v_width || !video.v_height ||
        video.v_width > 0x7fff || video.v_height > 0x7fff ||
        (video.v_depth != 0 && video.v_depth != 32) ||
        video.v_rowBytes < video.v_width * 4) {
        return false;
    }
    const uint64_t base = bar1->getPhysicalAddress();
    if (!base || video.v_baseAddr < base) {
        return false;
    }
    const uint64_t relative = video.v_baseAddr - base;
    if (video.v_offset > UINT64_MAX - relative) {
        return false;
    }
    const uint64_t offset = relative + video.v_offset;
    const uint64_t length = bar1->getLength();
    if (offset >= length || video.v_height > (length - offset) / video.v_rowBytes) {
        return false;
    }
    info->bar1_offset = offset;
    info->width = static_cast<uint32_t>(video.v_width);
    info->height = static_cast<uint32_t>(video.v_height);
    info->row_bytes = static_cast<uint32_t>(video.v_rowBytes);
    return true;
}

static bool bootFramebufferMode(IOPCIDevice *device, IODisplayModeInformation &mode) {
    auto *children = device->getChildIterator(gIOServicePlane);
    if (!children) {
        return false;
    }

    // IORegistry on Tahoe shows .Display_boot or NVDFramebuffer directly under
    // this PCI device. IOGraphicsTypes.h defines the IOFBConfig keys and DM payload.
    bool found = false;
    while (auto *object = children->getNextObject()) {
        auto *child = OSDynamicCast(IORegistryEntry, object);
        const char *name = child ? child->getName(gIOServicePlane) : nullptr;
        if (!name || (strcmp(name, ".Display_boot") != 0 &&
                      strcmp(name, "NVDFramebuffer") != 0)) {
            continue;
        }
        auto *property = child->copyProperty(kIOFBConfigKey);
        auto *config = OSDynamicCast(OSDictionary, property);
        auto *modes = config ? OSDynamicCast(OSArray, config->getObject(kIOFBModesKey)) : nullptr;
        if (modes && modes->getCount() == 1) {
            auto *entry = OSDynamicCast(OSDictionary, modes->getObject(0));
            auto *data = entry ? OSDynamicCast(OSData, entry->getObject(kIOFBModeDMKey)) : nullptr;
            if (data && data->getLength() == sizeof(mode)) {
                memcpy(&mode, data->getBytesNoCopy(), sizeof(mode));
                found = true;
            }
        }
        if (property) {
            property->release();
        }
        break;
    }
    children->release();
    return found;
}

bool nvd_xnu_boot_console_info(void *pci, NvdBootConsole *info) {
    if (!info) {
        return false;
    }
    *info = {};
    return platformConsoleInfo(pciDevice(pci), info);
}

bool nvd_xnu_boot_console_size(void *pci, uint32_t *width, uint32_t *height) {
    auto *device = pciDevice(pci);
    NvdBootConsole console = {};
    if (platformConsoleInfo(device, &console)) {
        *width = console.width;
        *height = console.height;
        return true;
    }
    IODisplayModeInformation mode = {};
    if (!bootFramebufferMode(device, mode) || !mode.nominalWidth || !mode.nominalHeight ||
        mode.nominalWidth > 0x7fff || mode.nominalHeight > 0x7fff ||
        (mode.flags & (kDisplayModeInterlacedFlag | kDisplayModeStretchedFlag))) {
        return false;
    }
    *width = mode.nominalWidth;
    *height = mode.nominalHeight;
    return true;
}

void *nvd_xnu_bar_map(void *pci, uint8_t bar) {
    if (bar > 1) {
        return nullptr;
    }
    auto *device = pciDevice(pci);
    auto *memory = barMemory(device, bar);
    if (!memory) {
        return nullptr;
    }
    // IOKit indices enumerate published memory ranges. A 64-bit BAR takes
    // two config dwords but has one range.
    for (unsigned index = 0; index < device->getDeviceMemoryCount(); ++index) {
        if (device->getDeviceMemoryWithIndex(index) == memory) {
            if (bar == 1) {
                auto *map = device->mapDeviceMemoryWithIndex(index, kIOMapWriteCombineCache);
                if (map) {
                    return map;
                }
            }
            return device->mapDeviceMemoryWithIndex(index, kIOMapInhibitCache);
        }
    }
    return nullptr;
}

static void *mapBarRange(void *pci, uint8_t bar, uint64_t offset, uint64_t length,
                         IOOptionBits options) {
    if (bar > 1 || length == 0) {
        return nullptr;
    }
    auto *memory = barMemory(pciDevice(pci), bar);
    if (!memory || offset > memory->getLength() || length > memory->getLength() - offset) {
        return nullptr;
    }
    auto subrange = IODeviceMemory::withSubRange(memory, offset, length);
    if (!subrange) {
        return nullptr;
    }
    auto *map = subrange->map(options);
    subrange->release();
    // IOMemoryDescriptor.h: check the actual IOMemoryMap segment, including
    // the subrange offset, before allowing the first volatile probe access.
    if (map) {
        IOByteCount contiguous = 0;
        const uint64_t base = memory->getPhysicalAddress();
        if (!base || offset > UINT64_MAX - base || map->getLength() != length ||
            map->getPhysicalSegment(0, &contiguous, kIOMemoryMapperNone) != base + offset ||
            contiguous < length) {
            map->release();
            return nullptr;
        }
    }
    return map;
}

void *nvd_xnu_bar_map_range(void *pci, uint8_t bar, uint64_t offset, uint64_t length) {
    return mapBarRange(pci, bar, offset, length,
                       bar == 1 ? kIOMapWriteCombineCache : kIOMapInhibitCache);
}

void *nvd_xnu_bar_map_range_uncached(void *pci, uint8_t bar, uint64_t offset, uint64_t length) {
    return mapBarRange(pci, bar, offset, length, kIOMapInhibitCache);
}

void nvd_xnu_bar_unmap(void *bar) {
    static_cast<IOMemoryMap *>(bar)->release();
}

bool nvd_xnu_mmio_read32(void *bar, uint64_t offset, uint32_t *value) {
    auto *reg = barRegister<uint32_t>(bar, offset);
    if (!reg) {
        return false;
    }
    *value = *reg;
    return true;
}

bool nvd_xnu_mmio_write32(void *bar, uint64_t offset, uint32_t value) {
    auto *reg = barRegister<uint32_t>(bar, offset);
    if (!reg) {
        return false;
    }
    *reg = value;
    return true;
}

bool nvd_xnu_mmio_read64(void *bar, uint64_t offset, uint64_t *value) {
    auto *reg = barRegister<uint64_t>(bar, offset);
    if (!reg) {
        return false;
    }
    *value = *reg;
    return true;
}

bool nvd_xnu_mmio_write64(void *bar, uint64_t offset, uint64_t value) {
    auto *reg = barRegister<uint64_t>(bar, offset);
    if (!reg) {
        return false;
    }
    *reg = value;
    return true;
}

bool nvd_xnu_dma_alloc(void *pci, size_t bytes, size_t alignment, bool scatter,
                       NvdDmaInfo *info) {
    *info = {};
    if (!bytes || bytes % PAGE_SIZE || alignment < PAGE_SIZE ||
        alignment > UINT32_MAX || (alignment & (alignment - 1)) ||
        (scatter && alignment != PAGE_SIZE)) {
        return false;
    }
    auto *memory = static_cast<DmaMemory *>(IOMallocZero(sizeof(DmaMemory)));
    if (!memory) {
        return false;
    }
    memory->bytes = bytes;
    memory->references = 1;
    constexpr IOOptionBits options = kIODirectionInOut | kIOMemoryMapperNone | kIOMemoryKernelUserShared;
    if (scatter) {
        memory->buffer = IOBufferMemoryDescriptor::inTaskWithOptions(
            kernel_task, options, bytes, alignment);
    } else {
        memory->buffer = IOBufferMemoryDescriptor::inTaskWithPhysicalMask(
            kernel_task, options | kIOMemoryPhysicallyContiguous,
            bytes, (kDmaLimit - 1) & ~(alignment - 1));
    }
    if (!memory->buffer) {
        nvd_xnu_dma_free(memory);
        return false;
    }
    memory->descriptor = memory->buffer;
    memory->prepared = memory->buffer->prepare(kIODirectionInOut) == kIOReturnSuccess;
    auto *cpu = memory->buffer->getBytesNoCopy();
    if (!memory->prepared || !cpu || !prepareCommand(pciDevice(pci), memory, alignment)) {
        nvd_xnu_dma_free(memory);
        return false;
    }

    uint64_t iova, length;
    if (!segmentAt(memory, 0, &iova, &length) || iova % alignment ||
        (!scatter && length != bytes)) {
        nvd_xnu_dma_free(memory);
        return false;
    }
    bzero(cpu, bytes);
    *info = {memory, cpu, iova};
    return true;
}

void *nvd_xnu_dma_import(void *pci, void *descriptor, size_t bytes, bool readOnly,
                         void *lease, void *caller) {
    auto *backing = static_cast<IOMemoryDescriptor *>(descriptor);
    const auto direction = readOnly ? kIODirectionOut : kIODirectionInOut;
    if (!pci || !backing || !bytes || bytes % PAGE_SIZE || bytes != backing->getLength() ||
        (!!lease != !!caller) || (caller && readOnly) ||
        (backing->getDirection() & direction) != direction) {
        return nullptr;
    }
    auto *memory = static_cast<DmaMemory *>(IOMallocZero(sizeof(DmaMemory)));
    if (!memory) {
        return nullptr;
    }
    backing->retain();
    memory->descriptor = backing;
    memory->bytes = bytes;
    memory->references = 1;
    // XNU IOMemoryDescriptor.h: serialize prepare/complete and keep the
    // descriptor wired for the entire I/O transfer. Never clear imported data.
    memory->prepared = backing->prepare(direction) == kIOReturnSuccess;
    if (!memory->prepared ||
        (caller && !nvdSameBackingPages(backing, static_cast<IOMemoryDescriptor *>(caller), bytes)) ||
        !prepareCommand(pciDevice(pci), memory, PAGE_SIZE)) {
        nvd_xnu_dma_free(memory);
        return nullptr;
    }
    memory->lease = static_cast<OSObject *>(lease);
    if (memory->lease) memory->lease->retain();
    return memory;
}

bool nvd_xnu_dma_segment(void *handle, uint64_t offset, uint64_t *iova, uint64_t *bytes) {
    return segmentAt(static_cast<DmaMemory *>(handle), offset, iova, bytes);
}

bool nvd_xnu_dma_physical(void *handle, uint64_t *base) {
    auto *memory = static_cast<DmaMemory *>(handle);
    IOByteCount contiguous = 0;
    // XNU IOMemoryDescriptor.h exposes CPU physical segments independently
    // of the IODMACommand's device-visible mapper address.
    const auto address = memory->descriptor->getPhysicalSegment(
        0, &contiguous, kIOMemoryMapperNone);
    if (!address || contiguous != memory->bytes) {
        return false;
    }
    *base = address;
    return true;
}

bool nvd_xnu_dma_read32(void *handle, uint64_t offset, uint32_t *value) {
    auto *word = dmaWord(static_cast<DmaMemory *>(handle), offset);
    if (!word) {
        return false;
    }
    *value = *word;
    __atomic_thread_fence(__ATOMIC_ACQUIRE);
    return true;
}

bool nvd_xnu_dma_write32(void *handle, uint64_t offset, uint32_t value) {
    auto *word = dmaWord(static_cast<DmaMemory *>(handle), offset);
    if (!word) {
        return false;
    }
    __atomic_thread_fence(__ATOMIC_RELEASE);
    *word = value;
    return true;
}

void nvd_xnu_dma_free(void *handle) {
    auto *memory = static_cast<DmaMemory *>(handle);
    if (memory->quarantined) {
        return;
    }
    // User-client clones and dispatch/close are serialized by NVDCore::fLock.
    if (memory->references > 1) {
        --memory->references;
        return;
    }
    if (memory->command) {
        memory->command->clearMemoryDescriptor();
        memory->command->release();
    }
    if (memory->descriptor) {
        if (memory->prepared) {
            memory->descriptor->complete();
        }
        memory->descriptor->release();
    }
    if (memory->lease) memory->lease->release();
    IOFree(memory, sizeof(DmaMemory));
}

void nvd_xnu_dma_retain(void *handle) {
    ++static_cast<DmaMemory *>(handle)->references;
}

void *nvd_xnu_dma_descriptor(void *handle) {
    return static_cast<DmaMemory *>(handle)->buffer;
}

void nvd_xnu_dma_quarantine(void *handle) {
    // Leave the descriptor wired and its DMA command prepared until reboot.
    static_cast<DmaMemory *>(handle)->quarantined = true;
}

void nvd_xnu_io_fence(void) {
    __atomic_thread_fence(__ATOMIC_SEQ_CST);
}

uint64_t nvd_xnu_now_ns(void) {
    uint64_t uptime, ns;
    clock_get_uptime(&uptime);
    absolutetime_to_nanoseconds(uptime, &ns);
    return ns;
}

uint32_t nvd_xnu_process_id(void) {
    // Apple public Kernel.framework sys/proc.h; unlike a kernel root's
    // sentinel PID, channel_alloc carries the calling process's real PID.
    return static_cast<uint32_t>(proc_selfpid());
}

void nvd_xnu_delay_us(uint32_t us) {
    while (us > 1000) {
        IODelay(1000);
        us -= 1000;
    }
    IODelay(us);
}

void nvd_xnu_sleep_ms(uint32_t ms) {
    IOSleep(ms);
}

void *nvd_xnu_mutex_alloc(void) { return IOLockAlloc(); }
void nvd_xnu_mutex_free(void *lock) { IOLockFree(static_cast<IOLock *>(lock)); }
void nvd_xnu_mutex_lock(void *lock) { IOLockLock(static_cast<IOLock *>(lock)); }
void nvd_xnu_mutex_unlock(void *lock) { IOLockUnlock(static_cast<IOLock *>(lock)); }
void *nvd_xnu_spin_alloc(void) { return IOSimpleLockAlloc(); }
void nvd_xnu_spin_free(void *lock) { IOSimpleLockFree(static_cast<IOSimpleLock *>(lock)); }

bool nvd_xnu_spin_lock_irqsave(void *lock) {
    return IOSimpleLockLockDisableInterrupt(static_cast<IOSimpleLock *>(lock));
}

void nvd_xnu_spin_unlock_irqrestore(void *lock, bool state) {
    IOSimpleLockUnlockEnableInterrupt(static_cast<IOSimpleLock *>(lock), state);
}

int32_t nvd_xnu_msi_index(void *pci) {
    int type;
    for (int index = 0; pciDevice(pci)->getInterruptType(index, &type) == kIOReturnSuccess; ++index) {
        if (type & (kIOInterruptTypePCIMessaged | kIOInterruptTypePCIMessagedX)) {
            return index;
        }
    }
    return -1;
}
