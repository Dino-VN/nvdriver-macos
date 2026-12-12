// SPDX-License-Identifier: MIT
#include "NVDResource.hpp"
#ifdef KERNEL
#include <IOKit/IODeviceMemory.h>
#endif

OSDefineMetaClassAndStructors(NVDAccel2Resource, IOAccelResource2)
OSDefineMetaClassAndStructors(NVDAccel2VidMemory, IOAccelVidMemory)

unsigned long long NVDAccel2VidMemory::getPhysicalSegment(unsigned long long offset,
                                                         unsigned long long *length)
{
    // IOAccelVidMemory::withPhysicalAddress / getPhysicalSegment, 25G342
    // 0x14bbabce / 0x14bbac1e. Clip each segment to the active scanout.
    uint64_t base;
    __builtin_memcpy(&base, reinterpret_cast<const char *>(this) + 0xc8, sizeof(base));
    return nvdresource::segment(base, getLength(), offset, length);
}

IOAccelSysMemory *NVDAccel2Resource::systemBacking() const
{
    // 25G342 newResourceWithIOSurfaceDeviceCache stores the retained
    // IOAccelSysMemory at +0x80. setBackingMemory uses the same field.
    IOAccelSysMemory *memory;
    __builtin_memcpy(&memory, reinterpret_cast<const char *>(this) + 0x80, sizeof(memory));
    return memory;
}

IOMemoryDescriptor *NVDAccel2Resource::copyBacking() const
{
    // The family gates transactions and mode changes. Hold an independent
    // reference for the duration of the CPU copy.
    auto *system = systemBacking();
    auto *memory = scanout_ ? scanout_ : (system ? system->memoryDescriptor() : nullptr);
    if (memory) memory->retain();
    return memory;
}

namespace nvdresource {
static bool verifiedBar1(IOFramebuffer *fb)
{
    // getVRAMRange may fall back to the GOP aperture when BAR1 is absent.
    auto *verified = fb->copyProperty("NVDVerifiedBAR1");
    const bool trusted = verified == kOSBooleanTrue;
    if (verified) verified->release();
    return trusted;
}
} // namespace nvdresource

IOAccelVidMemory *NVDAccel2Resource::bindFramebuffer(IOGraphicsAccelerator2 *accelerator,
                                                    IOFramebuffer *fb)
{
    if (scanout_ || systemBacking() || !accelerator || !fb || fb->isInactive() ||
        !fb->metaCast("NVDFramebuffer") || !fb->getProvider() ||
        fb->getProvider() != accelerator->getProvider()) return nullptr;
    if (!nvdresource::verifiedBar1(fb)) return nullptr;
    IODisplayModeID mode;
    IOIndex depth;
    IOPixelInformation pixel = {};
    if (fb->getCurrentDisplayMode(&mode, &depth) != kIOReturnSuccess || depth ||
        fb->getPixelInformation(mode, depth, kIOFBSystemAperture, &pixel) != kIOReturnSuccess ||
        pixel.bitsPerPixel != 32 || pixel.pixelType != kIORGBDirectPixels ||
        pixel.bitsPerComponent != 8 || pixel.componentCount != 3 ||
        pixel.componentMasks[0] != 0xff0000 || pixel.componentMasks[1] != 0xff00 ||
        pixel.componentMasks[2] != 0xff) return nullptr;

    // NVDFramebuffer::getApertureRange may cover larger inactive modes.
    // Only retain the active subrange after checking it against BAR1.
    auto *aperture = fb->getApertureRange(kIOFBSystemAperture);
    auto *vram = fb->getVRAMRange();
    if (aperture && vram) {
        IOByteCount span = 0, vramSpan = 0;
        const auto base = aperture->getPhysicalSegment(0, &span, kIOMemoryMapperNone);
        const auto vramBase = vram->getPhysicalSegment(0, &vramSpan, kIOMemoryMapperNone);
        const auto bytes = nvdresource::activeBytes(pixel.activeWidth, pixel.activeHeight,
                                                     pixel.bytesPerRow, span);
        if (nvdresource::contains(vramBase, vramSpan, base, bytes)) {
            scanout_ = IODeviceMemory::withSubRange(aperture, 0, bytes);
            if (scanout_) {
                core_ = copyMapCore(accelerator);
                target_ = {base, pixel.activeWidth, pixel.activeHeight, pixel.bytesPerRow};
                if (present(pixel, nullptr, nullptr, 0, 0, 0))
                    video_ = IOAccelVidMemory::withPhysicalAddress(accelerator, base, bytes);
                if (!video_) unbindFramebuffer();
            }
        }
    }
    if (vram) vram->release();
    if (aperture) aperture->release();
    // The family takes ownership of this reference at resource+0x88
    // and drops it before calling destroyFramebufferResource.
    return video_;
}

bool NVDAccel2Resource::present(const IOPixelInformation &pixel, const uint8_t *src,
                                uint8_t *dst, uint64_t pitch, uint64_t srcBytes,
                                uint64_t dstBytes) const
{
    if (!core_ || core_->isInactive() || pixel.activeWidth != target_.width ||
        pixel.activeHeight != target_.height || pixel.bytesPerRow != target_.pitch) return false;
    nvdpipe::Present request{target_, src, dst, pitch, srcBytes, dstBytes};
    return core_->callPlatformFunction(kNVDPresentScanout, false, &request,
                                       nullptr, nullptr, nullptr) == kIOReturnSuccess;
}

void NVDAccel2Resource::unbindFramebuffer()
{
    if (core_) core_->release();
    core_ = nullptr;
    target_ = {};
    if (scanout_) scanout_->release();
    scanout_ = nullptr;
    video_ = nullptr;
    prepared_ = 0;
}

bool NVDAccel2Resource::prepare()
{
    if (!scanout_) return IOAccelResource2::prepare();
    // The CPU present path uses the existing wired scanout. Never install
    // BAR1 pages into a GPU task as if they were pageable system memory.
    if (!video_ || prepared_ == UINT32_MAX || !video_->prepare()) return false;
    ++prepared_;
    return true;
}

void NVDAccel2Resource::complete()
{
    if (!scanout_) return IOAccelResource2::complete();
    if (prepared_) {
        --prepared_;
        video_->complete();
    }
}

void NVDAccel2Resource::free()
{
    unbindFramebuffer();
    IOAccelResource2::free();
}

unsigned long long NVDAccel2Resource::getLevelOffset(unsigned char, unsigned char, int *offset)
{
    // AppleParavirtResource 0x148a5dce, 0x148a5ddc return a zero register
    // and zero int output for the sole linear level.
    if (offset) *offset = 0;
    return 0;
}

unsigned long long NVDAccel2Resource::getBackingLevelOffset(unsigned char face,
                                                          unsigned char level, int *offset)
{
    return getLevelOffset(face, level, offset);
}

void NVDAccel2Resource::calculateIOSurfaceDeviceCacheVRAMBytes(unsigned long long *bytes,
                                                              unsigned long long *pitch)
{
    // IOAccelResource2::newResourceWithIOSurfaceDeviceCache, 0x14b8787c,
    // passes size and pitch. Our IOSurfaces stay in system memory.
    if (bytes) *bytes = 0;
    if (pitch) *pitch = 0;
}

IOMemoryDescriptor *NVDAccel2Resource::getApertureMemoryDescriptor(unsigned long long *offset)
{
    if (offset) *offset = 0;
    return nullptr;
}
