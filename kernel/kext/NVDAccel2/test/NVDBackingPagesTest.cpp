// SPDX-License-Identifier: MIT
#include <cassert>
#include <cstdint>
#include <cstdio>
using IOByteCount = uint64_t;
constexpr unsigned PAGE_SIZE = 4096, kIODirectionInOut = 3, kIOMemoryMapperNone = 1;
struct IOMemoryDescriptor {
    uint64_t pages[3] = {0x4000, 0x3000, 0x8000};
    IOByteCount length = sizeof(pages) / sizeof(pages[0]) * PAGE_SIZE;
    IOByteCount run = PAGE_SIZE;
    unsigned direction = kIODirectionInOut;
    auto getLength() const { return length; }
    auto getDirection() const { return direction; }
    auto getPhysicalSegment(IOByteCount off, IOByteCount *size, unsigned options) {
        assert(options == kIOMemoryMapperNone && off % PAGE_SIZE == 0 && off < length);
        *size = run;
        return pages[off / PAGE_SIZE];
    }
};
#include "../../NVDCore/NVDBackingPages.hpp"

int main() {
    IOMemoryDescriptor backing, caller;
    auto matches = [&] { return nvdSameBackingPages(&backing, &caller, backing.length); };
    assert(matches());
    for (unsigned i = 0; i < 3; ++i) {
        caller.pages[i] += PAGE_SIZE;
        assert(!matches());
        caller = backing;
    }
    caller.run--;
    assert(!matches());
    caller = backing;
    caller.length--;
    assert(!matches());
    caller = backing;
    caller.direction = 2;
    assert(!matches());
    caller = backing;
    backing.pages[1] = caller.pages[1] = 0;
    assert(!matches());
    backing.pages[1] = caller.pages[1] = 1;
    assert(!matches());
    puts("IOSurface backing page identity and write access checks passed");
}
