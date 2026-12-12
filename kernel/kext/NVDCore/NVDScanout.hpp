// SPDX-License-Identifier: MIT
#pragma once
#include <stdint.h>

// Synchronous kernel-only call. The pipe retains both mappings through
// the call. NVDCore serializes the check and CPU stores with modesets.
inline constexpr char kNVDPresentScanout[] = "NVDCorePresentScanout";

namespace nvdpipe {

// Include only visible bytes of the last row. Bound both strides and all
// arithmetic before mapping. The source stride is supplied by the IOSurface.
inline bool visibleSpan(uint32_t width, uint32_t height, uint64_t stride,
                        uint64_t length, uint64_t &span)
{
    const uint64_t row = uint64_t(width) * 4;
    if (!width || !height || row > stride || stride > UINT32_MAX || (stride & 3)) {
        return false;
    }
    span = uint64_t(height - 1) * stride + row;
    return span <= length;
}

inline bool copyRows(uint32_t width, uint32_t height,
                     const uint8_t *src, uint64_t srcPitch, uint64_t srcLength,
                     uint8_t *dst, uint64_t dstPitch, uint64_t dstLength)
{
    uint64_t span;
    if (!src || !dst || !visibleSpan(width, height, srcPitch, srcLength, span) ||
        !visibleSpan(width, height, dstPitch, dstLength, span)) return false;
    for (uint32_t y = 0; y < height; ++y) {
        __builtin_memcpy(dst + uint64_t(y) * dstPitch, src + uint64_t(y) * srcPitch,
                         uint64_t(width) * 4);
    }
    return true;
}

struct Scanout {
    uint64_t base;
    uint32_t width, height, pitch;
};

struct Present {
    Scanout target;
    const uint8_t *src;
    uint8_t *dst;
    uint64_t srcPitch, srcBytes, dstBytes;

    // NvdDisplayInfo comes from nv-xnu/src/display.rs::info. Only a
    // BAR1-visible active front buffer is eligible (desktop_scanout_ready).
    bool apply(const Scanout &active, uint64_t bytes) const {
        if (!active.base || active.base != target.base || active.width != target.width ||
            active.height != target.height || active.pitch != target.pitch ||
            !active.width || !active.height || active.pitch < uint64_t(active.width) * 4 ||
            uint64_t(active.pitch) * active.height > bytes) return false;
        if (!src && !dst) return !srcPitch && !srcBytes && !dstBytes;
        if (!copyRows(target.width, target.height, src, srcPitch, srcBytes,
                      dst, target.pitch, dstBytes)) return false;
        // Fence write-combined stores before the family retires the source.
        __atomic_thread_fence(__ATOMIC_SEQ_CST);
        return true;
    }
};

} // namespace nvdpipe
