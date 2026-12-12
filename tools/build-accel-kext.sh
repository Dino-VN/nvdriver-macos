#!/usr/bin/env bash
set -euo pipefail

# Build NVDAccel.kext (Stage 1 public IOAccelerator kext for Metal discovery)
# Output lives on APFS under $NVD_BUILD (default: $HOME/nvd-build) because
# /Volumes/Data is exFAT. This script NEVER loads or installs the kext.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

NVD_BUILD="${NVD_BUILD:-$HOME/nvd-build}"
OBJ_DIR="$NVD_BUILD/obj/NVDAccel"
KEXT_BUNDLE="$NVD_BUILD/NVDAccel.kext"
KEXT_BIN="$KEXT_BUNDLE/Contents/MacOS/NVDAccel"

KEXT_SRC_DIR="$REPO_ROOT/kernel/kext/NVDAccel"

SDK="$(xcrun --show-sdk-path)"
DEPLOY_TARGET="${NVD_MACOSX_DEPLOYMENT_TARGET:-$(xcrun --show-sdk-version)}"
KERNEL_HEADERS="$SDK/System/Library/Frameworks/Kernel.framework/Headers"
CLANG_RESOURCE_DIR="$(xcrun clang++ -print-resource-dir)"
CC_KEXT_LIB="$CLANG_RESOURCE_DIR/lib/darwin/libclang_rt.cc_kext.a"

if [[ ! -f "$CC_KEXT_LIB" ]]; then
    echo "error: libclang_rt.cc_kext.a not found at $CC_KEXT_LIB" >&2
    exit 1
fi

mkdir -p "$OBJ_DIR" "$KEXT_BUNDLE/Contents/MacOS"

echo "==> [1/2] Compiling C/C++ IOKit kext sources (NVDAccel)"
COMMON_CFLAGS=(
    -arch x86_64
    -mkernel
    -O2
    -mmacosx-version-min="$DEPLOY_TARGET"
    -isysroot "$SDK"
    -isystem "$KERNEL_HEADERS"
    -DKERNEL
    -DAPPLE
    -DNeXT
    -Wall
    -Wextra
    -Werror
    -Wno-deprecated-declarations
)

xcrun clang++ "${COMMON_CFLAGS[@]}" -fapple-kext -std=c++17 \
    -c "$KEXT_SRC_DIR/NVDAccel.cpp" -o "$OBJ_DIR/NVDAccel.o"

xcrun clang "${COMMON_CFLAGS[@]}" \
    -c "$KEXT_SRC_DIR/NVDAccel_info.c" -o "$OBJ_DIR/NVDAccel_info.o"

echo "==> [2/2] Linking $KEXT_BUNDLE"
xcrun clang++ \
    -arch x86_64 \
    -mkernel \
    -fapple-kext \
    -mmacosx-version-min="$DEPLOY_TARGET" \
    -isysroot "$SDK" \
    -nostdlib \
    -Xlinker -kext \
    -Xlinker -dead_strip \
    "$OBJ_DIR/NVDAccel.o" \
    "$OBJ_DIR/NVDAccel_info.o" \
    -lkmod \
    -lkmodc++ \
    "$CC_KEXT_LIB" \
    -o "$KEXT_BIN"

cp "$KEXT_SRC_DIR/Info.plist" "$KEXT_BUNDLE/Contents/Info.plist"

echo "==> Built: $KEXT_BUNDLE"
file "$KEXT_BIN"

if [[ "${1:-}" == "--verify" ]]; then
    echo "==> [verify] Running static checks (no loading)"
    plutil -lint "$KEXT_BUNDLE/Contents/Info.plist"

    TMP_DIR="$(mktemp -d)"
    trap 'rm -rf "$TMP_DIR"' EXIT

    kmutil libraries -p "$KEXT_BUNDLE" --all-symbols > "$TMP_DIR/kmutil.txt"
    nm -u "$KEXT_BIN" | sort -u > "$TMP_DIR/nm_undef.txt"
    grep -E '^\t\t' "$TMP_DIR/kmutil.txt" | awk '{print $1}' | sort -u > "$TMP_DIR/kmutil_found.txt"

    UNDEF_COUNT="$(wc -l < "$TMP_DIR/nm_undef.txt" | tr -d ' ')"
    FOUND_COUNT="$(wc -l < "$TMP_DIR/kmutil_found.txt" | tr -d ' ')"
    UNRESOLVED="$(comm -23 "$TMP_DIR/nm_undef.txt" "$TMP_DIR/kmutil_found.txt")"
    if [[ -n "$UNRESOLVED" ]]; then
        echo "FAIL: unresolved kernel symbols:" >&2
        echo "$UNRESOLVED" >&2
        exit 1
    fi
    echo "  symbols: $FOUND_COUNT/$UNDEF_COUNT resolved via kmutil libraries"

    kmutil libraries -p "$KEXT_BUNDLE" --xml > "$TMP_DIR/kmutil.plist"
    plutil -extract OSBundleLibraries json -r -o "$TMP_DIR/required.json" "$TMP_DIR/kmutil.plist"
    plutil -extract OSBundleLibraries json -r -o "$TMP_DIR/declared.json" "$KEXT_BUNDLE/Contents/Info.plist"
    if ! diff -u "$TMP_DIR/declared.json" "$TMP_DIR/required.json"; then
        echo "FAIL: OSBundleLibraries differ from kmutil library requirements" >&2
        exit 1
    fi
    if grep -q "IOAcceleratorFamily2" "$TMP_DIR/declared.json"; then
        echo "FAIL: private IOAcceleratorFamily2 dependency detected" >&2
        exit 1
    fi
    echo "  OSBundleLibraries: matches kmutil libraries (public KPIs only)"

    DISASM="$TMP_DIR/NVDAccel.disasm"
    otool -tV "$KEXT_BIN" > "$DISASM"
    XMM_COUNT="$(grep -cE '%(x|y|z)mm[0-9]' "$DISASM" || true)"
    MMX_COUNT="$(grep -cE '%mm[0-7]' "$DISASM" || true)"
    RZ_COUNT="$(grep -cE -- '-[0-9a-fx]+\(%rsp\)' "$DISASM" || true)"
    echo "  NVDAccel: xmm/ymm/zmm=$XMM_COUNT mmx=$MMX_COUNT redzone_neg_rsp=$RZ_COUNT"
    if [[ "$XMM_COUNT" != "0" || "$MMX_COUNT" != "0" || "$RZ_COUNT" != "0" ]]; then
        echo "FAIL: forbidden vector/red-zone instructions detected in NVDAccel" >&2
        exit 1
    fi

    nm "$KEXT_BIN" > "$TMP_DIR/nm_all.txt"
    for SYM in _kmod_info __ZN8NVDAccel10gMetaClassE __ZN18NVDAccelUserClient10gMetaClassE; do
        if ! grep -q " $SYM\$" "$TMP_DIR/nm_all.txt"; then
            echo "FAIL: missing expected symbol $SYM in $KEXT_BIN" >&2
            exit 1
        fi
    done
    echo "==> Static verification PASSED"
fi
