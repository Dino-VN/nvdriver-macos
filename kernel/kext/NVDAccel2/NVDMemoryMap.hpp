// SPDX-License-Identifier: MIT
#pragma once

#if defined(KERNEL)
#include "IOAcceleratorFamily2_25G342.hpp"
#endif
#include "../NVDCore/NVDQueueBridge.hpp"

// IOAccelSysMemory::MetaClass::alloc returns null on 25G342. The family
// initializes and owns the memory. Require permission-aware lookup even
// when the resource did not request an explicit option comparison.
class NVDAccel2SysMemory final : public IOAccelSysMemory {
    OSDeclareDefaultStructors(NVDAccel2SysMemory)
protected:
    IOAccelMemoryMap *createMappingInTaskAtAddressLength(
        IOAccelTask *, unsigned int, unsigned long long, unsigned long long) override;
};
static_assert(sizeof(NVDAccel2SysMemory) == sizeof(IOAccelSysMemory));

#if defined(KERNEL)
// SystemKC 25G342, IOAcceleratorFamily2 487.4.4. Slot order and parameter
// ABI: IOAcceleratorFamily2_25G342.vtables.tsv and AppleParavirtMemoryMap
// (docs/metal-abi-dumps/kernel-vtables-summary.txt). See docs/IOACCEL2-MAP.md
// for the measured call sites and object layout.
class IOAccelMemoryMap : public OSObject {
    OSDeclareAbstractStructors(IOAccelMemoryMap)

public:
    void release() const override;
    using OSObject::init;
    virtual bool init(IOGraphicsAccelerator2 *, IOAccelTask *, IOAccelMemory *, unsigned int); // 35
    virtual bool matchOptionBits(unsigned int); // 36
    virtual unsigned long long getGPUVirtualAddress(); // 37
    virtual unsigned long long getGPUVirtualAddressForUserProcess(); // 38
    virtual bool prepare(); // 39
    virtual void complete(); // 40
    virtual bool compatibleWith(IOAccelMemoryMap *); // 41
    virtual bool allocGPUVirtualAddress(); // 42
    virtual bool reserveGPUVirtualAddress(unsigned long long, unsigned long long); // 43
    virtual void freeGPUVirtualAddress(); // 44
    virtual unsigned long long getLength() const; // 45

protected:
    void free() override;
    virtual bool commitIntoGPUPageTable() = 0; // 46
    virtual void releaseFromGPUPageTable() = 0; // 47
    virtual void updateGPUPageTable() = 0; // 48
    virtual unsigned long long getGPUVirtualAddressLengthForUserProcess(); // 49
    virtual unsigned long long getAssignedGPUVirtualAddressLength() const; // 50
    virtual IOAccelUnmeasuredResult _RESERVEDIOAccelMemoryMap1();
    virtual IOAccelUnmeasuredResult _RESERVEDIOAccelMemoryMap2();
    virtual IOAccelUnmeasuredResult _RESERVEDIOAccelMemoryMap3();
    virtual IOAccelUnmeasuredResult _RESERVEDIOAccelMemoryMap4();
    virtual IOAccelUnmeasuredResult _RESERVEDIOAccelMemoryMap5();
    virtual bool redirect(IOAccelMemory *); // 56

    // IOAccelMemoryMap::init and IOAccelTask::allocate/deallocate. The family
    // uses the index directly to address its range allocator array.
    uint32_t rangeIndex() const {
        uint32_t index;
        __builtin_memcpy(&index, familyStorage_ + (0x78 - sizeof(OSObject)), sizeof(index));
        return index;
    }

private:
    alignas(8) unsigned char familyStorage_[0x118 - sizeof(OSObject)];
};

static_assert(sizeof(IOAccelMemoryMap) == 0x118 && alignof(IOAccelMemoryMap) == 8);
#endif

class NVDAccel2MemoryMap final : public IOAccelMemoryMap {
    OSDeclareDefaultStructors(NVDAccel2MemoryMap)

public:
    using IOAccelMemoryMap::init;
    bool init(IOGraphicsAccelerator2 *, IOAccelTask *, IOAccelMemory *, unsigned int) override;
    bool matchOptionBits(unsigned int) override;
    bool prepare() override;
    bool allocGPUVirtualAddress() override;
    bool reserveGPUVirtualAddress(unsigned long long, unsigned long long) override { return false; }
    unsigned long long getLength() const override { return request_.length; }

protected:
    void free() override;
    bool commitIntoGPUPageTable() override;
    void releaseFromGPUPageTable() override;
    void updateGPUPageTable() override;
    bool redirect(IOAccelMemory *) override { return false; }

private:
    bool validBacking() const;
    bool validAddress(uint64_t) const;
    IOService *core_ = nullptr;
    IOAccelSysMemory *system_ = nullptr; // retained by IOAccelMemoryMap::init
    NVDAccelMemoryMapRequest request_{};
    bool failed_ = false;
};
