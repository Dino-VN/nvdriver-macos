// SPDX-License-Identifier: MIT
#pragma once

enum class NVDFirmwareStart { Manual, Resource, Embedded };

// 25G342 TU106 boot recorded in docs/M5I-DESKTOP.md: GSP replaces the
// console's BAR1 mapping before the two-way host probe can be validated.
// Defer both automatic paths on a display boot. Selector 14 remains usable.
constexpr NVDFirmwareStart nvdFirmwareStart(unsigned level, bool display,
                                            bool embedded, bool earlyOptIn) {
    if (!level) return NVDFirmwareStart::Manual;
    if (level != 9 || !display) return NVDFirmwareStart::Resource;
    return embedded && earlyOptIn ? NVDFirmwareStart::Embedded : NVDFirmwareStart::Manual;
}

static_assert(nvdFirmwareStart(9, true, true, false) == NVDFirmwareStart::Manual);
static_assert(nvdFirmwareStart(9, true, false, true) == NVDFirmwareStart::Manual);
static_assert(nvdFirmwareStart(9, true, false, false) == NVDFirmwareStart::Manual);
static_assert(nvdFirmwareStart(9, true, true, true) == NVDFirmwareStart::Embedded);
static_assert(nvdFirmwareStart(9, false, true, true) == NVDFirmwareStart::Resource);
static_assert(nvdFirmwareStart(0, true, true, true) == NVDFirmwareStart::Manual);
