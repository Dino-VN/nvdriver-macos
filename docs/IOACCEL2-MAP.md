# IOAccelMemoryMap on 25G342

The family owns allocation, eviction, wire counts and map lists.
[NVDMemoryMap.inc](../kernel/kext/NVDAccel2/NVDMemoryMap.inc) imports a
complete IOAccelSysMemory descriptor into a per-task GPU address space via
the [NVDCore bridge](IOACCEL2-BRIDGE.md). The range allocator starts empty
and receives the 64–960 GiB interval. Address zero remains unavailable.
Only index zero, page-aligned lengths up to 64 MiB, and read-only or
read/write access are supported. Fixed reservations, redirect, write-only
access, partial descriptors and physical-address bypass are rejected.

## Measured interfaces

SystemKC IOAcceleratorFamily2 487.4.4, x86_64. Addresses are unslid.

- IOAccelTask::init retains its first allocator at +0x168 and records
  available bytes at +0x68. The loops at 0x14b9de6a and 0x14b9e024
  acquire and drop references. IOAccelTask::allocate indexes by the
  map field at +0x78, initialized to zero at 0x14bb7322.
- IOAccelSysMemory::withMemoryDescriptor retains the descriptor stored at
  +0xd0. IOAccelSysMemory::free releases it. The family map retains the
  memory in IOAccelMemoryMap::init and removes itself in free.
- IOAccelMemory::createMappingInTaskAtAddressLength at 0x14b67355 only
  consults matchOptionBits with option 8. NVD forces that comparison so
  cached mappings cannot silently change permissions. Access bits 1 and 2
  follow IOAccelResource2::initialize at 0x14b88f03 and the SDK direction
  flags. IOAccelMemoryMap::init reads options 0x10 and 0x20 at
  0x14bb72dc and 0x14bb72c6.
- IOAccelMemoryMap::commit_pte tests slot 46 as a boolean. release_pte
  and update_pte call slots 47 and 48. A failed update invalidates reuse
  and the wrapper balances the family prepare count. A failed unmap leaves
  the DMA pages pinned until the bridge confirms teardown.

## Verification

`bash tools/test-accel2-map.sh` passed on host doubles, including nested
prepare, eviction, reference counts, invalid directions, VA limits,
descriptor replacement and rejected bridge tokens. The linked map and
system memory tables passed 57/57 and 66/66 slots with
`bash tools/build-accel2-kext.sh --verify`. The private type-8 queues use
separate RM roots. Actual IOAccel client mappings and GPU access to these
addresses remain unverified.
