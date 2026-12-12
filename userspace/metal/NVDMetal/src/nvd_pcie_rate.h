// SPDX-License-Identifier: MIT
#pragma once
#include <stdint.h>

// PCI Express Base Specification, Link Capabilities and Link Status:
// speed [3:0], width [9:4]. Generations match nv-core/src/gpu/pcie_bif.rs.
// MTLDevice.h maxTransferRate is a one-way theoretical bytes/s ceiling.
// A link can idle at Gen1, so bound the speed by capabilities, not idle speed.
static inline uint64_t nvd_pcie_max_rate(uint32_t endpoint, uint32_t bridge, uint32_t status)
{
    static const uint64_t transfers[] = {
        0, 2500000000ULL, 5000000000ULL, 8000000000ULL, 16000000000ULL, 32000000000ULL
    };
    unsigned gen = endpoint & 15, lanes = (endpoint >> 4) & 63;
    if (bridge) {
        unsigned speed = bridge & 15, width = (bridge >> 4) & 63;
        if (speed < gen) gen = speed;
        if (width < lanes) lanes = width;
    }
    unsigned negotiated = (status >> 4) & 63;
    if (status && negotiated < lanes) lanes = negotiated;
    if (!gen || gen >= sizeof(transfers)/sizeof(transfers[0])) return 0;
    switch (lanes) {
    case 1: case 2: case 4: case 8: case 12: case 16: case 32: break;
    default: return 0;
    }
    // PCIe physical layer encoding: 8b/10b up to Gen2, then 128b/130b.
    uint64_t raw = transfers[gen] * lanes;
    return gen <= 2 ? raw / 10 : raw * 16 / 130;
}
