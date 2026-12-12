// SPDX-License-Identifier: MIT
#pragma once

#include <stdint.h>
#include "../NVDCore/NVDScanout.hpp"

namespace nvdpipe {

// IOAccelDisplayPipeTransaction2::{make_flip_transaction,getPlaneSrcRect,
// getPlaneDstRect}, 25G342 SystemKC. The rectangles use four binary32 values.
// Keep XMM registers out of the kext. All nonzero 16-bit pixel dimensions
// used by IOAccelDisplayPipe::init_framebuffer_resource are exact in binary32.
struct RectBits {
    uint32_t x, y, width, height;
};
static_assert(sizeof(RectBits) == 16);

inline uint32_t dimensionBits(uint32_t pixels)
{
    if (!pixels || pixels > 0xffff) return 0;
    const unsigned exponent = 31u - static_cast<unsigned>(__builtin_clz(pixels));
    return ((127u + exponent) << 23) | ((pixels << (23 - exponent)) & 0x7fffffu);
}

inline bool fullFrame(const RectBits &rect, uint32_t width, uint32_t height)
{
    return width && height && width <= 0xffff && height <= 0xffff &&
           !rect.x && !rect.y && rect.width == dimensionBits(width) &&
           rect.height == dimensionBits(height);
}

} // namespace nvdpipe

#if defined(KERNEL)
#include "IOAcceleratorFamily2_25G342.hpp"
class NVDAccel2;
#endif

#if defined(KERNEL) || defined(NVD_RESOURCE_TEST)
class NVDAccel2DisplayPipe final : public IOAccelDisplayPipe {
    OSDeclareDefaultStructors(NVDAccel2DisplayPipe)
public:
    void adoptMode(NVDAccel2 *owner);

protected:
    void displayModeDidChange() override;
    IOReturn validateTransaction(IOAccelDisplayPipeTransaction2 *) override;
    IOReturn performTransaction(IOAccelDisplayPipeTransaction2 *) override;
    bool isTransactionComplete(IOAccelDisplayPipeTransaction2 *) override;

private:
    IOReturn process(IOAccelDisplayPipeTransaction2 *, bool present);
    // The family serializes perform and the completion check on the pipe
    // workloop. Never keep a pointer to a transaction after it is retired.
    NVDAccel2 *owner_ = nullptr; // accelerator owns the display machine and pipe
    uint64_t copiedFrames_ = 0;
    unsigned completedID_ = 0;
    bool completed_ = false;
};
#endif
