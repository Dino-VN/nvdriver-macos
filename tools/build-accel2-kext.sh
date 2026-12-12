#!/usr/bin/env bash
# SPDX-License-Identifier: MIT

set -euo pipefail

if [[ $# -gt 1 || ($# -eq 1 && $1 != --verify) ]]; then
    echo "Usage: bash tools/build-accel2-kext.sh [--verify]" >&2
    exit 2
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SRC_DIR="$SCRIPT_DIR/../kernel/kext/NVDAccel2"
NVD_BUILD="${NVD_BUILD:-$HOME/nvd-build}"
BUNDLE="$NVD_BUILD/NVDAccel2.kext"
BINARY="$BUNDLE/Contents/MacOS/NVDAccel2"
PLIST="$BUNDLE/Contents/Info.plist"
SDK="$(xcrun --sdk macosx --show-sdk-path)"
DEPLOY_TARGET="${NVD_MACOSX_DEPLOYMENT_TARGET:-$(xcrun --sdk macosx --show-sdk-version)}"
KERNEL_HEADERS="$SDK/System/Library/Frameworks/Kernel.framework/Headers"
CC_KEXT_LIB="$(xcrun clang++ -print-resource-dir)/lib/darwin/libclang_rt.cc_kext.a"
OBJ_DIR="$NVD_BUILD/obj/NVDAccel2"

if [[ "$(sw_vers -buildVersion)" != 25G342 ]]; then
    echo "NVDAccel2 requires macOS build 25G342" >&2
    exit 1
fi
FAMILY_PLIST=/System/Library/Extensions/IOAcceleratorFamily2.kext/Contents/Info.plist
if [[ "$(plutil -extract CFBundleVersion raw "$FAMILY_PLIST")" != 487.4.4 ]]; then
    echo "NVDAccel2 requires IOAcceleratorFamily2 487.4.4" >&2
    exit 1
fi

mkdir -p "$OBJ_DIR" "$BUNDLE/Contents/MacOS"
KERNEL_FLAGS=(
    -arch x86_64 -mkernel -O2 -mmacosx-version-min="$DEPLOY_TARGET"
    -isysroot "$SDK" -isystem "$KERNEL_HEADERS" -DKERNEL -Wall -Wextra -Werror
    -Wno-deprecated-declarations
)
xcrun clang++ "${KERNEL_FLAGS[@]}" -std=c++17 -c "$SRC_DIR/NVDAccel2.cpp" -o "$OBJ_DIR/NVDAccel2.o"
xcrun clang "${KERNEL_FLAGS[@]}" -c "$SRC_DIR/NVDAccel2_info.c" -o "$OBJ_DIR/NVDAccel2_info.o"
xcrun clang++ -arch x86_64 -mkernel -mmacosx-version-min="$DEPLOY_TARGET" -isysroot "$SDK" \
    -nostdlib -Xlinker -kext -Xlinker -dead_strip "$OBJ_DIR/NVDAccel2.o" "$OBJ_DIR/NVDAccel2_info.o" \
    -lkmod -lkmodc++ "$CC_KEXT_LIB" -o "$BINARY"
cp "$SRC_DIR/Info.plist" "$PLIST"
file "$BINARY"

PROBE="$NVD_BUILD/nvd-ioaccel2-probe"
xcrun clang -arch x86_64 -std=c11 -Wall -Wextra -Werror -O2 -isysroot "$SDK" \
    "$SCRIPT_DIR/../userspace/tools/nvd-ioaccel2-probe/nvd_ioaccel2_probe.c" \
    -framework IOKit -framework CoreFoundation -o "$PROBE"
echo "  Shared-memory probe: $PROBE"

if [[ "${1:-}" != --verify ]]; then
    exit 0
fi

plutil -lint "$PLIST"
CHECK_DIR="$(mktemp -d "$NVD_BUILD/accel2-verify.XXXXXX")"
trap 'rm -rf "$CHECK_DIR"' EXIT

KC_DIR=/System/Library/KernelCollections
KMLIB_ARGS=(
    -a x86_64 -r /System/Library/Extensions -p "$BUNDLE"
    -B "$KC_DIR/BootKernelExtensions.kc"
    -S "$KC_DIR/SystemKernelExtensions.kc"
)
export LC_ALL=C
kmutil libraries "${KMLIB_ARGS[@]}" --all-symbols > "$CHECK_DIR/libraries.txt"
nm -u "$BINARY" | sort -u > "$CHECK_DIR/imports.txt"
awk '$2 == "in" && $1 ~ /^_/ { print $1 }' "$CHECK_DIR/libraries.txt" |
    sort -u > "$CHECK_DIR/resolved.txt"
comm -23 "$CHECK_DIR/imports.txt" "$CHECK_DIR/resolved.txt" > "$CHECK_DIR/unresolved.txt"
if [[ -s "$CHECK_DIR/unresolved.txt" ]]; then
    echo "FAIL: unresolved kernel imports" >&2
    cat "$CHECK_DIR/unresolved.txt" >&2
    exit 1
fi

awk '$2 == "in" && $4 == "com.apple.iokit.IOAcceleratorFamily2" { print $1 }' \
    "$CHECK_DIR/libraries.txt" | sort -u > "$CHECK_DIR/family.txt"
FAMILY_COUNT="$(wc -l < "$CHECK_DIR/family.txt" | tr -d ' ')"
IMPORT_COUNT="$(wc -l < "$CHECK_DIR/imports.txt" | tr -d ' ')"
echo "  symbols: $IMPORT_COUNT/$IMPORT_COUNT resolved ($FAMILY_COUNT from IOAcceleratorFamily2)"

kmutil libraries "${KMLIB_ARGS[@]}" --xml > "$CHECK_DIR/required.plist"
plutil -extract OSBundleLibraries json -r -o "$CHECK_DIR/required.json" "$CHECK_DIR/required.plist"
plutil -extract OSBundleLibraries json -r -o "$CHECK_DIR/declared.json" "$PLIST"
diff -u "$CHECK_DIR/declared.json" "$CHECK_DIR/required.json"
echo "  OSBundleLibraries: matches kmutil libraries"

nm "$BINARY" > "$CHECK_DIR/symbols.txt"
if ! grep -q ' _kmod_info$' "$CHECK_DIR/symbols.txt"; then
    echo "FAIL: missing _kmod_info in $BINARY" >&2
    exit 1
fi
otool -tV "$BINARY" > "$CHECK_DIR/disassembly.txt"
VECTOR_COUNT="$(grep -cE '%[xyz]mm[0-9]' "$CHECK_DIR/disassembly.txt" || true)"
MMX_COUNT="$(grep -cE '%mm[0-7]' "$CHECK_DIR/disassembly.txt" || true)"
RED_ZONE_COUNT="$(grep -cE -- '-[0-9a-fx]+\(%rsp\)' "$CHECK_DIR/disassembly.txt" || true)"
echo "  xmm/ymm/zmm=$VECTOR_COUNT mmx=$MMX_COUNT redzone_neg_rsp=$RED_ZONE_COUNT"
if [[ "$VECTOR_COUNT" != 0 || "$MMX_COUNT" != 0 || "$RED_ZONE_COUNT" != 0 ]]; then
    echo "FAIL: vector or red-zone instructions found" >&2
    exit 1
fi
python3 "$SRC_DIR/verify_vtable.py" "$BINARY" \
    --system-kc "$KC_DIR/SystemKernelExtensions.kc" --boot-kc "$KC_DIR/BootKernelExtensions.kc"
echo "==> Static verification PASSED"
