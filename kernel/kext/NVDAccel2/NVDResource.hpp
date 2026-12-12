// SPDX-License-Identifier: MIT
#pragma once

#include <stdint.h>
#include "../NVDCore/NVDScanout.hpp"

namespace nvdresource {

// NVDFramebuffer::getPixelInformation supplies a linear 32-bit surface.
// IOAccelDisplayPipe::init_framebuffer_resource (25G342 0x14baf51f)
// narrows width and height to 16 bits and multiplies pitch in 32 bits.
inline uint64_t activeBytes(uint32_t width, uint32_t height, uint64_t pitch,
                            uint64_t apertureSize)
{
    if (!width || !height || width > UINT16_MAX || height > UINT16_MAX ||
        pitch < uint64_t(width) * 4 || (pitch & 3) || pitch > UINT32_MAX / height)
        return 0;
    const uint64_t bytes = pitch * height;
    return bytes <= apertureSize ? bytes : 0;
}

inline bool contains(uint64_t base, uint64_t size, uint64_t start, uint64_t bytes)
{
    return base && size && size - 1 <= UINT64_MAX - base && bytes && bytes <= size &&
           start >= base && start - base <= size - bytes;
}

inline uint64_t segment(uint64_t base, uint64_t bytes, uint64_t offset, uint64_t *length)
{
    if (!length) return 0;
    *length = 0;
    if (offset >= bytes || !contains(base, bytes, base, bytes)) return 0;
    *length = bytes - offset;
    return base + offset;
}

} // namespace nvdresource

#ifdef KERNEL
#include "IOAcceleratorFamily2_25G342.hpp"
#include <IOKit/graphics/IOFramebuffer.h>
#endif

#if defined(KERNEL) || defined(NVD_RESOURCE_TEST)

// Physical storage is owned by NVDFramebuffer. IOAccelVidMemory's
// withPhysicalAddress sets the wired bit, so it needs no VRAM allocator.
class NVDAccel2VidMemory final : public IOAccelVidMemory {
    OSDeclareDefaultStructors(NVDAccel2VidMemory)
protected:
    bool allocPhysical() override { return false; }
    void deallocPhysical() override {}
    unsigned long long getPhysicalSegment(unsigned long long, unsigned long long *) override;
};

class NVDAccel2Resource final : public IOAccelResource2 {
    OSDeclareDefaultStructors(NVDAccel2Resource)
public:
    IOAccelVidMemory *bindFramebuffer(IOGraphicsAccelerator2 *, IOFramebuffer *);
    void unbindFramebuffer();
    IOMemoryDescriptor *copyBacking() const;
    bool present(const IOPixelInformation &, const uint8_t *, uint8_t *,
                 uint64_t, uint64_t, uint64_t) const;

protected:
    bool prepare() override;
    void complete() override;
    void free() override;
    // The single linear backing is coherent. There is no paging buffer
    // or user-visible video aperture. See AppleParavirtResource slots
    // 58, 60–65 and IOAccelResource2::allocDataBufferMemory on 25G342.
    void rebuildPagingBuffer() override {}
    unsigned long long getLevelOffset(unsigned char, unsigned char, int *) override;
    unsigned long long getBackingLevelOffset(unsigned char, unsigned char, int *) override;
    void calculateIOSurfaceDeviceCacheVRAMBytes(unsigned long long *, unsigned long long *) override;
    bool addToAperture() override { return false; }
    void removeFromAperture() override {}
    IOMemoryDescriptor *getApertureMemoryDescriptor(unsigned long long *) override;

private:
    IOAccelSysMemory *systemBacking() const;
    IOMemoryDescriptor *scanout_ = nullptr;
    IOService *core_ = nullptr;
    nvdpipe::Scanout target_{};
    IOAccelVidMemory *video_ = nullptr;
    unsigned prepared_ = 0;
};
#endif
