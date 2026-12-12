#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Verify the x86_64 25G342 IOAcceleratorFamily2 ABI against a linked kext."""

import argparse
from collections import defaultdict
from dataclasses import dataclass
from mmap import ACCESS_READ, mmap
from pathlib import Path
import re
from struct import Struct, error as StructError, unpack_from
import sys
from uuid import UUID

# Apple SDK usr/include/mach-o/{loader,nlist,reloc,fixup-chains}.h.
LC_SEGMENT_64 = 0x19
LC_SYMTAB = 2
LC_DYSYMTAB = 0xB
LC_UUID = 0x1B
LC_FILESET_ENTRY = 0x80000035
MH_KEXT_BUNDLE = 0xB
MH_FILESET = 0xC
N_SECT = 0xE
S_ATTR_INSTRUCTIONS = 0x80000400
EXTERNAL_POINTER_RELOC = 0x0E
LOCAL_POINTER_RELOC = 0x06
PURE = "___cxa_pure_virtual"

FAMILY = "com.apple.iokit.IOAcceleratorFamily2"
GRAPHICS = "com.apple.iokit.IOGraphicsFamily"
INTEL = "com.apple.driver.AppleIntelKBLGraphics"
AMD = "com.apple.kext.AMDRadeonX6000"
PARAVIRT = "com.apple.driver.AppleParavirtGPU"
KERNEL = "com.apple.kernel"

ACCEL = "IOGraphicsAccelerator2"
DISPLAY = "IOAccelDisplayMachine"
EVENT = "IOAccelEventMachine2"
FAST_EVENT = "IOAccelEventMachineFast2"
TASK = "IOAccelTask"
DEVICE = "IOAccelDevice2"
SHARED = "IOAccelSharedUserClient2"
MEMORY = "IOAccelMemory"
SYS_MEMORY = "IOAccelSysMemory"
VID_MEMORY = "IOAccelVidMemory"
MAP = "IOAccelMemoryMap"
RESOURCE = "IOAccelResource2"
SUBMITTER = "IOAccelSubmitter2"
QUEUE = "IOAccelCommandQueue"
PIPE = "IOAccelDisplayPipe"
ABI = {
    "IOAccelerator": (GRAPHICS, "IOService", 0x88),
    ACCEL: (FAMILY, "IOAccelerator", 0xDD8),
    DISPLAY: (FAMILY, "IOService", 0x178),
    EVENT: (FAMILY, "OSObject", 0xF0),
    FAST_EVENT: (FAMILY, EVENT, 0xD30),
    TASK: (FAMILY, "OSObject", 0x258),
    MEMORY: (FAMILY, "OSObject", 0xB0),
    SYS_MEMORY: (FAMILY, MEMORY, 0x198),
    VID_MEMORY: (FAMILY, MEMORY, 0x110),
    MAP: (FAMILY, "OSObject", 0x118),
    RESOURCE: (FAMILY, "OSObject", 0x180),
    DEVICE: (FAMILY, "IOUserClient", 0x188),
    SHARED: (FAMILY, "IOUserClient", 0x168),
    SUBMITTER: (FAMILY, "IOUserClient", 0x568),
    QUEUE: (FAMILY, SUBMITTER, 0x6A8),
    PIPE: (FAMILY, "IOService", 0x318),
}

NVD_ACCEL_OVERRIDES = {
    0: "D1Ev",
    1: "D0Ev",
    7: "K12getMetaClassEv",
    18: "4freeEv",
    183: "5probeEP9IOServicePi",
    184: "5startEP9IOService",
    185: "4stopEP9IOService",
    215: "20callPlatformFunctionEPK8OSSymbolbPvS3_S3_S3_",
    239: "13newUserClientEP4taskPvjPP12IOUserClient",
    280: "15createVidMemoryEP14IOAccelShared2P16IOAccelResource2yPv",
    282: "14createResourceEP14IOAccelShared2j",
    288: "24resourceTypeForIOSurfaceEP9IOSurface",
    289: "17createDisplayPipeEP13IOFramebufferj",
    329: "14newDisplayPipeEv",
    348: "15newCommandQueueEv",
}
NVD_DISPLAY_OVERRIDES = {
    0: "D1Ev",
    1: "D0Ev",
    7: "K12getMetaClassEv",
    266: "4initEP22IOGraphicsAccelerator2",
    267: "5startEP11IOPCIDevice",
    271: "23initFramebufferResourceEjjP13IOFramebufferP16IOAccelResource2",
    272: "26destroyFramebufferResourceEjjP13IOFramebufferP16IOAccelResource2",
    283: "17found_framebufferEP13IOFramebuffer",
    268: "4stopEv",
}
NVD_EVENT_OVERRIDES = {
    0: "D1Ev",
    1: "D0Ev",
    7: "K12getMetaClassEv",
    35: "4initEP22IOGraphicsAccelerator2ji",
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def class_name(name):
    return f"{len(name)}{name}"


def member(owner, suffix):
    return "__ZN" + class_name(owner) + suffix


def cstring(data, offset):
    end = data.find(b"\0", offset)
    require(end >= offset, f"unterminated Mach-O string at {offset:#x}")
    return data[offset:end].decode("utf-8")


@dataclass(frozen=True)
class Section:
    addr: int
    size: int
    offset: int
    flags: int


@dataclass(frozen=True)
class Symbol:
    name: str
    addr: int
    section: int


class Image:
    def __init__(self, data, offset=0):
        self.data = data
        self.entries = {}
        self.sections = [None]  # nlist_64.n_sect values are one-based
        self.segments = []
        self.commands = {}
        magic, cpu, _, self.kind, count, commands_size, _, _ = unpack_from("<8I", data, offset)
        require(magic == 0xFEEDFACF and cpu == 0x01000007, "expected thin x86_64 Mach-O")
        pos = offset + 32
        end = pos + commands_size
        for _ in range(count):
            cmd, size = unpack_from("<II", data, pos)
            require(size >= 8 and pos + size <= end, "invalid Mach-O load command")
            self.commands[cmd] = pos
            if cmd == LC_FILESET_ENTRY:
                _, fileoff, nameoff = unpack_from("<QQI", data, pos + 8)
                self.entries[cstring(data, pos + nameoff)] = fileoff
            if cmd == LC_SEGMENT_64:
                vm, _, fileoff, filesize, _, _, nsects, _ = unpack_from("<4Q4I", data, pos + 24)
                if filesize:
                    self.segments.append((vm, fileoff, filesize))
                for index in range(nsects):
                    addr, length, start, _, _, _, flags = unpack_from("<QQ5I", data, pos + 104 + index * 80)
                    self.sections.append(Section(addr, length, start, flags))
            pos += size
        require(pos == end, "invalid Mach-O load command length")
        self.symbols = []
        self.definitions = {}
        self.code = defaultdict(set)
        if LC_SYMTAB in self.commands:
            self.read_symbols()

    def read_symbols(self):
        symoff, count, strings, _ = unpack_from("<4I", self.data, self.commands[LC_SYMTAB] + 8)
        nlist = Struct("<IBBHQ")
        for index in range(count):
            strx, kind, section, _, addr = nlist.unpack_from(self.data, symoff + index * nlist.size)
            name = cstring(self.data, strings + strx)
            item = Symbol(name, addr, section)
            self.symbols.append(item)
            if kind & 0xEE == N_SECT and section:
                self.definitions[name] = item
                if self.sections[section].flags & S_ATTR_INSTRUCTIONS:
                    self.code[addr].add(name)

    def file_offset(self, addr):
        for vm, offset, size in self.segments:
            if vm <= addr < vm + size:
                return offset + addr - vm
        raise ValueError(f"unmapped address {addr:#x}")

    def vtable_words(self, owner):
        sym = self.definitions["__ZTV" + class_name(owner)]
        section = self.sections[sym.section]
        end = min(
            (s.addr for s in self.definitions.values() if s.section == sym.section and s.addr > sym.addr),
            default=section.addr + section.size,
        )
        size = end - sym.addr
        require(size > 16 and size % 8 == 0, f"{owner}: invalid vtable extent")
        start = section.offset + sym.addr - section.addr
        words = unpack_from(f"<{size // 8}Q", self.data, start)
        require(words[:2] == (0, 0), f"{owner}: expected a primary vtable with no RTTI")
        return sym.addr + 16, words[2:]

    def pointer_relocations(self):
        offsets = unpack_from("<4I", self.data, self.commands[LC_DYSYMTAB] + 64)
        result = {}
        for reloc_offset, count, external in ((offsets[0], offsets[1], True), (offsets[2], offsets[3], False)):
            for index in range(count):
                addr, info = unpack_from("<II", self.data, reloc_offset + index * 8)
                require(addr not in result, f"duplicate relocation at {addr:#x}")
                target = info & 0xFFFFFF
                result[addr] = (info >> 24, self.symbols[target].name if external else None)
        return result


def cache_pointer(word, bases):
    # dyld_chained_ptr_64_kernel_cache_rebase. SKC rebases use cache level 0
    # for BootKC and 1 for SKC. Ignore next, the link delta within a page.
    require(word & 0x8007FFFF00000000 == 0, f"unexpected x86_64 cache pointer {word:#x}")
    level = (word >> 30) & 3
    require(level < len(bases), f"unexpected kernel collection level {level}")
    return bases[level] + (word & 0x3FFFFFFF)


def vtable_slots(image, owner, targets):
    start, words = image.vtable_words(owner)
    slots = [targets(start + slot * 8, word) for slot, word in enumerate(words)]
    require(None in slots, f"{owner}: missing kext vtable terminator")
    end = slots.index(None)
    require(all(s is None for s in slots[end:]), f"{owner}: data after kext vtable terminator")
    return slots[:end]


def match_slots(owner, actual, expected):
    require(len(actual) == len(expected), f"{owner}: expected {len(expected)} slots, found {len(actual)}")
    for slot, (names, name) in enumerate(zip(actual, expected)):
        require(name in names, f"{owner} slot {slot}: expected {name}, found {', '.join(sorted(names))}")


def overrides(base, vendor, vendor_owner, explicit):
    result = dict(explicit)
    for slot, symbol in enumerate(base):
        if symbol == PURE:
            prefix = "__ZN" + class_name(vendor_owner)
            require(vendor[slot].startswith(prefix), f"{vendor_owner} slot {slot}: missing implementation")
            result[slot] = vendor[slot][len(prefix):]
    return result


def check_derived(bundle, owner, superclass, expected, overrides):
    relocs = bundle.pointer_relocations()
    require(min(vm for vm, _, _ in bundle.segments) == 0, "unexpected kext relocation base")
    superclass_ref = bundle.definitions[member(owner, "10superClassE")]
    target = relocs.get(superclass_ref.addr)
    require(target == (EXTERNAL_POINTER_RELOC, member(superclass, "10gMetaClassE")),
            f"{owner}: unexpected superclass relocation")

    def target_names(addr, word):
        kind, symbol = relocs.get(addr, (None, None))
        if kind == EXTERNAL_POINTER_RELOC:
            require(word == 0, f"{owner}: unexpected vtable relocation addend at {addr:#x}")
            return {symbol}
        if word == 0 and kind is None:
            return None
        require(kind == LOCAL_POINTER_RELOC and word in bundle.code,
                f"{owner}: unexpected vtable slot at {addr:#x}")
        return bundle.code[word]

    for slot, suffix in overrides.items():
        if suffix.startswith("K"):
            expected[slot] = "__ZNK" + class_name(owner) + suffix[1:]
        else:
            expected[slot] = member(owner, suffix)
    require(PURE not in expected, f"{owner}: unimplemented pure virtual")
    match_slots(owner, vtable_slots(bundle, owner, target_names), expected)
    print(f"  {owner}: {len(expected)}/{len(expected)} slots match {superclass}")


def read_manifest(path):
    tables = {}
    for line in path.read_text().splitlines():
        if not line or line.startswith("#"):
            continue
        if line.startswith("[") and line.endswith("]"):
            owner = line[1:-1]
            require(owner not in tables, f"duplicate manifest table {owner}")
            rows = tables[owner] = []
        else:
            index, symbol = line.split("\t")
            require(int(index) == len(rows), f"{owner}: manifest slot {index} out of order")
            rows.append(symbol)
    return tables


def check_skc_superclass(image, bases, owner, parent, parent_image):
    superclass = image.definitions[member(owner, "10superClassE")]
    pointer = unpack_from("<Q", image.data, image.file_offset(superclass.addr))[0]
    parent_meta = parent_image.definitions[member(parent, "10gMetaClassE")]
    require(cache_pointer(pointer, bases) == parent_meta.addr, f"{owner}: unexpected SKC superclass")


def check_metaclass(system, image, bases, owner, parent, size, parent_image, constructor):
    c1 = image.definitions[member(owner, "9MetaClassC1Ev")]
    start = image.file_offset(c1.addr)
    # SKC MetaClass::MetaClass passes the instance size in ecx and calls
    # OSMetaClass::OSMetaClass through a RIP-relative __BRANCH_STUBS entry.
    code = image.data[start:start + 48]
    match = re.search(rb"\xb9(.{4})\xe8(.{4})", code, re.DOTALL)
    require(match is not None, f"{owner}: missing OSMetaClass size immediate")
    actual = int.from_bytes(match[1], "little")
    require(actual == size, f"{owner}: SKC instance size {actual:#x}, expected {size:#x}")
    stub = c1.addr + match.end() + int.from_bytes(match[2], "little", signed=True)
    stub_bytes = system.file_offset(stub)
    require(system.data[stub_bytes:stub_bytes + 2] == b"\xff\x25",
            f"{owner}: expected indirect OSMetaClass constructor stub")
    got = stub + 6 + unpack_from("<i", system.data, stub_bytes + 2)[0]
    call_target = cache_pointer(unpack_from("<Q", system.data, system.file_offset(got))[0], bases)
    require(call_target == constructor, f"{owner}: unexpected OSMetaClass constructor target")

    check_skc_superclass(image, bases, owner, parent, parent_image)
    print(f"  {owner}: SKC superclass {parent}, instance size {size:#x}")


def method_name(symbol):
    owner = re.match(r"__ZNK?(\d+)", symbol)
    require(owner is not None, f"expected a C++ method symbol, found {symbol}")
    suffix = symbol[owner.end() + int(owner[1]):]
    if suffix in ("D0Ev", "D1Ev"):
        return suffix
    method = re.match(r"\d+", suffix)
    require(method is not None, f"unrecognized C++ member symbol {symbol}")
    return suffix[method.end():method.end() + int(method[0])]


def check_vendor(owner, base, slots, intel_slots):
    count = len(base)
    require(len(slots) >= count, f"{owner}: truncated accelerator vtable")
    changed = 0
    for slot, (family, vendor) in enumerate(zip(base, slots)):
        if family == vendor:
            continue
        changed += 1
        expected = intel_slots[slot] if family == PURE else family
        # Both unnamed AMD targets are pinned by address in the manifest.
        if vendor.startswith("0x"):
            require(owner == "AMDRadeonX6000_AMDGraphicsAccelerator" and slot in (209, 319),
                    f"{owner} slot {slot}: unexpected unnamed target")
            continue
        require(method_name(expected) == method_name(vendor),
                f"{owner} slot {slot}: {vendor} disagrees with {expected}")
    print(f"  SystemKC: {count}/{count} {owner} slots cross-checked ({changed} overrides)")


def verify(skc_data, bkc_data, binary_data, tables):
    system, boot, binary = Image(skc_data), Image(bkc_data), Image(binary_data)
    require(system.kind == boot.kind == MH_FILESET, "expected BootKC and SystemKC filesets")
    require(binary.kind == MH_KEXT_BUNDLE, "expected a linked kext bundle")
    for collection, name, expected in (
        (system, "SystemKC", "93336203-88e3-aa73-08fc-7c9f4d7b21e0"),
        (boot, "BootKC", "63c931a6-a4c0-ab5d-e2fb-d1712b1143db"),
    ):
        pos = collection.commands[LC_UUID] + 8
        require(UUID(bytes=collection.data[pos:pos + 16]) == UUID(expected), f"{name}: UUID differs from 25G342")

    images = {key: Image(skc_data, system.entries[key]) for key in (FAMILY, GRAPHICS, INTEL, AMD, PARAVIRT)}
    images[KERNEL] = Image(bkc_data, boot.entries[KERNEL])
    bases = tuple(min(vm for vm, _, _ in kc.segments) for kc in (boot, system))
    code = defaultdict(set)
    for image in images.values():
        for addr, names in image.code.items():
            code[addr].update(names)

    def cache_targets(_, word):
        if word == 0:
            return None
        addr = cache_pointer(word, bases)
        return code.get(addr, {f"{addr:#x}"})

    ctor = images[KERNEL].definitions["__ZN11OSMetaClassC2EPKcPKS_j"].addr
    for owner, (entry, parent, size) in ABI.items():
        parent_image = images[ABI[parent][0]] if parent in ABI else images[KERNEL]
        check_metaclass(system, images[entry], bases, owner, parent, size, parent_image, ctor)
    for owner in (TASK, DEVICE, SHARED, SYS_MEMORY):
        require(PURE not in tables[owner], f"{owner}: unexpected pure virtual")

    intel, amd = "IntelAccelerator", "AMDRadeonX6000_AMDGraphicsAccelerator"
    paravirt_display, paravirt_event = "AppleParavirtDisplayMachine", "AppleParavirtEventMachine"
    paravirt_sys = "AppleParavirtSysMemory"
    paravirt_vid = "AppleParavirtVidMemory"
    paravirt_pipe, paravirt_resource = "AppleParavirtDisplayPipe", "AppleParavirtResource"
    for owner, expected in tables.items():
        entry = {intel: INTEL, amd: AMD, paravirt_display: PARAVIRT, paravirt_event: PARAVIRT,
                 paravirt_pipe: PARAVIRT, paravirt_resource: PARAVIRT, paravirt_sys: PARAVIRT,
                 paravirt_vid: PARAVIRT}.get(owner)
        if entry is None:
            entry = ABI[owner][0]
        match_slots(owner, vtable_slots(images[entry], owner, cache_targets), expected)

    for owner, count, pure in ((MAP, 57, {46, 47, 48}), (VID_MEMORY, 69, {43, 61, 62}),
                               (RESOURCE, 79, {58, 60, 61, 62, 63, 64, 65})):
        slots = tables[owner]
        require(len(slots) == count and {i for i, symbol in enumerate(slots) if symbol == PURE} == pure,
                f"{owner}: unexpected slot count or pure virtuals")
        print(f"  SystemKC: {count}/{count} {owner} slots match, {len(pure)} pure virtuals")

    require(len(tables[MEMORY]) == 60 and len(tables[SYS_MEMORY]) == 66,
            "unexpected memory slot count")
    check_skc_superclass(images[PARAVIRT], bases, paravirt_sys, SYS_MEMORY, images[FAMILY])
    for slot, name in enumerate(tables[SYS_MEMORY]):
        if slot not in (0, 1, 7):
            require(tables[paravirt_sys][slot] == name, f"unexpected system memory override {slot}")
    meta = {0: "D1Ev", 1: "D0Ev", 7: "K12getMetaClassEv"}
    check_derived(binary, "NVDAccel2SysMemory", SYS_MEMORY, tables[SYS_MEMORY].copy(),
                  {**meta, 40: "34createMappingInTaskAtAddressLengthEP11IOAccelTaskjyy"})
    check_derived(binary, "NVDAccel2MemoryMap", MAP, tables[MAP].copy(), {
        **meta, 18: "4freeEv",
        35: "4initEP22IOGraphicsAccelerator2P11IOAccelTaskP13IOAccelMemoryj",
        36: "15matchOptionBitsEj", 39: "7prepareEv", 42: "22allocGPUVirtualAddressEv",
        43: "24reserveGPUVirtualAddressEyy", 45: "K9getLengthEv",
        46: "22commitIntoGPUPageTableEv", 47: "23releaseFromGPUPageTableEv",
        48: "18updateGPUPageTableEv", 56: "8redirectEP13IOAccelMemory",
    })
    check_derived(binary, "NVDAccel2DisplayPipe", PIPE, tables[PIPE].copy(), {
        **meta, 270: "20displayModeDidChangeEv",
        276: "19validateTransactionEP30IOAccelDisplayPipeTransaction2",
        277: "18performTransactionEP30IOAccelDisplayPipeTransaction2",
        278: "21isTransactionCompleteEP30IOAccelDisplayPipeTransaction2",
    })

    require(len(tables[PIPE]) == len(tables[paravirt_pipe]) == 306,
            "unexpected display-pipe slot count")
    require(PURE not in tables[PIPE], "unexpected display-pipe pure virtual")
    for owner, base_owner in ((paravirt_pipe, PIPE), (paravirt_resource, RESOURCE),
                              (paravirt_vid, VID_MEMORY)):
        check_skc_superclass(images[PARAVIRT], bases, owner, base_owner, images[FAMILY])
        base_slots, vendor_slots = tables[base_owner], tables[owner]
        require(len(base_slots) == len(vendor_slots), f"{owner}: slot count differs")
        overrides_count = 0
        for index, (family_symbol, vendor_symbol) in enumerate(zip(base_slots, vendor_slots)):
            if family_symbol == vendor_symbol:
                continue
            overrides_count += 1
            if family_symbol == PURE:
                require(vendor_symbol.startswith(member(owner, "")),
                        f"{owner} slot {index}: pure virtual lacks a vendor implementation")
            else:
                require(method_name(family_symbol) == method_name(vendor_symbol),
                        f"{owner} slot {index}: incompatible override")
        print(f"  SystemKC: {len(base_slots)}/{len(base_slots)} {owner} slots cross-checked ({overrides_count} overrides)")

    base = tables[ACCEL]
    count = len(base)
    require(count == 350, "expected 350 IOGraphicsAccelerator2 slots")
    require(base.count(PURE) == 17, "expected 17 IOGraphicsAccelerator2 pure virtuals")
    for owner, entry in ((intel, INTEL), (amd, AMD)):
        check_skc_superclass(images[entry], bases, owner, ACCEL, images[FAMILY])
        check_vendor(owner, base, tables[owner], tables[intel])
    print(f"  SystemKC: {count}/{count} {ACCEL} slots match the 25G342 ABI table")

    for owner, superclass, vendor, explicit in (
        ("NVDAccel2", ACCEL, intel, NVD_ACCEL_OVERRIDES),
        ("NVDAccel2VidMemory", VID_MEMORY, paravirt_vid, meta),
        ("NVDAccel2Resource", RESOURCE, paravirt_resource,
         {**meta, 18: "4freeEv", 46: "7prepareEv", 47: "8completeEv"}),
        ("NVDAccel2DisplayMachine", DISPLAY, paravirt_display, NVD_DISPLAY_OVERRIDES),
        ("NVDAccel2EventMachine", FAST_EVENT, paravirt_event, NVD_EVENT_OVERRIDES),
    ):
        base = tables[superclass]
        expected = overrides(base, tables[vendor], vendor, explicit)
        check_derived(binary, owner, superclass, base.copy(), expected)

    require(len(tables[SUBMITTER]) == 316 and len(tables[QUEUE]) == 337,
            "unexpected submitter or queue vtable size")
    check_derived(binary, "NVDAccel2DiagnosticQueue", QUEUE, tables[QUEUE].copy(), {
        0: "D1Ev",
        1: "D0Ev",
        7: "K12getMetaClassEv",
        18: "4freeEv",
        184: "5startEP9IOService",
        185: "4stopEP9IOService",
        193: "8finalizeEj",
        206: "6attachEP9IOService",
        266: "14externalMethodEjP25IOExternalMethodArgumentsP24IOExternalMethodDispatchP8OSObjectPv",
        286: "11clientCloseEv",
        292: "19clientMemoryForTypeEjPjPP18IOMemoryDescriptor",
    })


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    kc_dir = Path("/System/Library/KernelCollections")
    parser.add_argument("--system-kc", type=Path, default=kc_dir / "SystemKernelExtensions.kc")
    parser.add_argument("--boot-kc", type=Path, default=kc_dir / "BootKernelExtensions.kc")
    args = parser.parse_args()
    try:
        tables = read_manifest(Path(__file__).with_name("IOAcceleratorFamily2_25G342.vtables.tsv"))
        queue_tables = read_manifest(Path(__file__).with_name("IOAcceleratorFamily2_25G342.queue-slots.tsv"))
        require(tables.keys().isdisjoint(queue_tables), "duplicate queue manifest table")
        tables.update(queue_tables)
        display_tables = read_manifest(Path(__file__).with_name("IOAcceleratorFamily2_25G342.display-slots.tsv"))
        require(tables.keys().isdisjoint(display_tables), "duplicate display manifest table")
        tables.update(display_tables)
        memory = read_manifest(Path(__file__).with_name("IOAcceleratorFamily2_25G342.memory-slots.tsv"))
        require(tables.keys().isdisjoint(memory), "duplicate memory manifest table")
        tables.update(memory)
        with args.system_kc.open("rb") as system, args.boot_kc.open("rb") as boot, args.binary.open("rb") as binary:
            with mmap(system.fileno(), 0, access=ACCESS_READ) as skc, mmap(boot.fileno(), 0, access=ACCESS_READ) as bkc:
                verify(skc, bkc, binary.read(), tables)
    except (KeyError, OSError, StructError, ValueError) as error:
        print(f"FAIL: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
