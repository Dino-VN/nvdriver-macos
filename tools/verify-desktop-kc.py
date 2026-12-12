#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Check an isolated three-kext desktop link against the early staging package."""

import argparse
import hashlib
from pathlib import Path
import struct
import sys
from uuid import UUID

# Share the Apple SDK mach-o/loader.h parser used for the family ABI check.
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "kernel/kext/NVDAccel2"))
from verify_vtable import Image, LC_UUID, MH_FILESET, MH_KEXT_BUNDLE, require

NAMES = ("NVDCore", "NVDFramebuffer", "NVDAccel2")


def image_uuid(image):
    require(image.kind == MH_KEXT_BUNDLE and LC_UUID in image.commands,
            "expected a kext with a UUID")
    pos = image.commands[LC_UUID] + 8
    return UUID(bytes=image.data[pos:pos + 16])


def verify(collection, pkgroot):
    kc = Image(collection.read_bytes())
    require(kc.kind == MH_FILESET, "expected an x86_64 fileset")
    expected = {"org.nvdriver." + name for name in NAMES}
    require(set(kc.entries) == expected, "unexpected link contents: " + str(sorted(kc.entries)))
    extensions = pkgroot / "Library/Extensions"
    for name in NAMES:
        contents = extensions / (name + ".kext") / "Contents"
        original = Image((contents / "MacOS" / name).read_bytes())
        linked = Image(kc.data, kc.entries["org.nvdriver." + name])
        uid = image_uuid(linked)
        require(uid == image_uuid(original), name + " UUID mismatch")
        print(name, str(uid).upper())
        if name == "NVDCore":
            firmware = (contents / "Resources/gsp_tu10x.bin").read_bytes()
            digest = hashlib.sha256(firmware).hexdigest()
            # Pinned releases in docs/FIRMWARE.md, same as package/stage.sh.
            require(digest in {
                "369602eb3c63a398c0532052317938389a3d29e0f5660179dd15b47cda177df2",
                "92dcc3062da0f452cddbeba97cab1ab89f4b8aec90a5df704d5fdea73665aab9",
            }, "unrecognized TU10x firmware")
            offset = kc.data.find(firmware)
            require(original.data.count(firmware) == 1 and offset >= 0 and
                    kc.data.find(firmware, offset + 1) < 0 and
                    any(start <= offset and offset + len(firmware) <= start + size
                        for _, start, size in linked.segments),
                    "expected one matching embedded firmware image in NVDCore")
            print("TU10x", len(firmware), "bytes, SHA-256", digest)
    print("PASS: isolated desktop link only. Boot admission and GPU operation untested.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("collection", type=Path, help="newly built test fileset")
    parser.add_argument("pkgroot", type=Path, help="early firmware staging tree")
    args = parser.parse_args()
    try:
        verify(args.collection, args.pkgroot)
    except (OSError, ValueError, KeyError, IndexError, struct.error) as exc:
        sys.exit(f"error: {exc}")
