// SPDX-License-Identifier: MIT
#pragma once

// XNU osfmk/console/video_console.c, initialize_screen: bit 0 marks a
// physical address and v_physaddr excludes the low two bits. Preserve
// the remaining page offset for both GOP consumers.
constexpr unsigned long nvdConsolePhysicalBase(unsigned long address) {
    return address & ~3UL;
}

static_assert(nvdConsolePhysicalBase(0x840000001UL) == 0x840000000UL);
static_assert(nvdConsolePhysicalBase(0x840000107UL) == 0x840000104UL);
