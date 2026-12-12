// SPDX-License-Identifier: MIT
#pragma once

// Both descriptors must be prepared for kIODirectionInOut. See XNU
// IOMemoryDescriptor.h, getPhysicalSegment: kIOMemoryMapperNone requests
// CPU physical addresses. Device IOVAs are not proof of page identity.
inline bool nvdSameBackingPages(IOMemoryDescriptor *backing, IOMemoryDescriptor *caller,
                                IOByteCount bytes) {
    if (!bytes || bytes % PAGE_SIZE || !backing || !caller ||
        backing->getLength() != bytes || caller->getLength() != bytes ||
        (caller->getDirection() & kIODirectionInOut) != kIODirectionInOut) return false;
    for (IOByteCount offset = 0; offset < bytes; offset += PAGE_SIZE) {
        IOByteCount a = 0, b = 0;
        const auto pa = backing->getPhysicalSegment(offset, &a, kIOMemoryMapperNone);
        const auto pb = caller->getPhysicalSegment(offset, &b, kIOMemoryMapperNone);
        if (!pa || pa % PAGE_SIZE || pa != pb || a < PAGE_SIZE || b < PAGE_SIZE) return false;
    }
    return true;
}
