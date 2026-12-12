#!/usr/bin/env bash
set -euo pipefail

# Build NVDCore.kext (Rust nv-core + nv-xnu staticlib + C++ IOKit shell)
# Output lives on APFS under $NVD_BUILD (default: $HOME/nvd-build) because
# /Volumes/Data is exFAT. This script NEVER loads or installs the kext.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

export PATH="$HOME/.cargo/bin:$PATH"

NVD_BUILD="${NVD_BUILD:-$HOME/nvd-build}"
RUST_TARGET_DIR="$NVD_BUILD/nv-xnu"
OBJ_DIR="$NVD_BUILD/obj/NVDCore"
KEXT_BUNDLE="$NVD_BUILD/NVDCore.kext"
KEXT_BIN="$KEXT_BUNDLE/Contents/MacOS/NVDCore"
FIRMWARE="$NVD_BUILD/firmware/gsp_tu10x.bin"
RESOURCE_DIR="$KEXT_BUNDLE/Contents/Resources"

VERIFY=false
EARLY_FIRMWARE=false
REQUIRE_FIRMWARE=false
for arg in "$@"; do
    case "$arg" in
        --verify) VERIFY=true ;;
        --with-firmware) REQUIRE_FIRMWARE=true ;;
        --early-firmware) EARLY_FIRMWARE=true; REQUIRE_FIRMWARE=true ;;
        *)
            echo "usage: $0 [--verify] [--with-firmware] [--early-firmware]" >&2
            exit 2 ;;
    esac
done

if $REQUIRE_FIRMWARE && [[ ! -f "$FIRMWARE" ]]; then
    echo "error: $FIRMWARE is missing; run tools/fetch-firmware.sh" >&2
    exit 1
fi

# Keep this opt-in binary out of the normal stage.sh input directory.
if $EARLY_FIRMWARE; then
    OBJ_DIR="$NVD_BUILD/early/obj/NVDCore"
    KEXT_BUNDLE="$NVD_BUILD/early/NVDCore.kext"
    KEXT_BIN="$KEXT_BUNDLE/Contents/MacOS/NVDCore"
    RESOURCE_DIR="$KEXT_BUNDLE/Contents/Resources"
fi

TARGET_JSON="$REPO_ROOT/kernel/targets/x86_64-apple-kernel.json"
RUST_CRATE_DIR="$REPO_ROOT/kernel/nv-xnu"
KEXT_SRC_DIR="$REPO_ROOT/kernel/kext/NVDCore"

SDK="$(xcrun --show-sdk-path)"
DEPLOY_TARGET="${NVD_MACOSX_DEPLOYMENT_TARGET:-$(xcrun --show-sdk-version)}"
KERNEL_HEADERS="$SDK/System/Library/Frameworks/Kernel.framework/Headers"
CLANG_RESOURCE_DIR="$(xcrun clang++ -print-resource-dir)"
CC_KEXT_LIB="$CLANG_RESOURCE_DIR/lib/darwin/libclang_rt.cc_kext.a"

if [[ ! -f "$CC_KEXT_LIB" ]]; then
    echo "error: libclang_rt.cc_kext.a not found at $CC_KEXT_LIB" >&2
    exit 1
fi

mkdir -p "$RUST_TARGET_DIR" "$OBJ_DIR" "$KEXT_BUNDLE/Contents/MacOS"

echo "==> [1/3] Building Rust staticlib (nv-xnu + nv-core) for x86_64-apple-kernel"
(
    cd "$RUST_CRATE_DIR"
    MACOSX_DEPLOYMENT_TARGET="$DEPLOY_TARGET" \
    CARGO_TARGET_DIR="$RUST_TARGET_DIR" \
    RUSTFLAGS="-C embed-bitcode=no ${RUSTFLAGS:-}" \
    cargo +nightly build \
        -Z json-target-spec \
        -Z build-std=core,alloc \
        --target "$TARGET_JSON" \
        --release
)

RUST_STATICLIB="$RUST_TARGET_DIR/x86_64-apple-kernel/release/libnv_xnu.a"
if [[ ! -f "$RUST_STATICLIB" ]]; then
    echo "error: expected Rust staticlib at $RUST_STATICLIB" >&2
    exit 1
fi

echo "==> [2/3] Compiling C/C++ IOKit kext sources (NVDCore)"
COMMON_CFLAGS=(
    -arch x86_64
    -mkernel
    -O2
    -mmacosx-version-min="$DEPLOY_TARGET"
    -isysroot "$SDK"
    -isystem "$KERNEL_HEADERS"
    -I"$RUST_CRATE_DIR/include"
    -DKERNEL
    -DAPPLE
    -DNeXT
    -Wall
    -Wextra
    -Wno-deprecated-declarations
)

EXTRA_OBJECTS=()
if $EARLY_FIRMWARE; then
    # Pinned complete TU10x containers, docs/FIRMWARE.md section 2.
    digest="$(shasum -a 256 "$FIRMWARE" | awk '{print $1}')"
    case "$digest" in
        369602eb3c63a398c0532052317938389a3d29e0f5660179dd15b47cda177df2|\
        92dcc3062da0f452cddbeba97cab1ab89f4b8aec90a5df704d5fdea73665aab9) ;;
        *) echo "error: unrecognized TU10x firmware SHA-256" >&2; exit 1 ;;
    esac
    (cd "$(dirname "$FIRMWARE")" && xcrun clang -arch x86_64 -c \
        "$KEXT_SRC_DIR/NVDEarlyFirmware.s" -o "$OBJ_DIR/NVDEarlyFirmware.o")
    EXTRA_OBJECTS+=("$OBJ_DIR/NVDEarlyFirmware.o")
    COMMON_CFLAGS+=(-DNVD_EARLY_FIRMWARE=1)
fi

xcrun clang++ "${COMMON_CFLAGS[@]}" -fapple-kext -std=c++17 \
    -c "$KEXT_SRC_DIR/NVDCore.cpp" -o "$OBJ_DIR/NVDCore.o"

xcrun clang++ "${COMMON_CFLAGS[@]}" -fapple-kext -std=c++17 \
    -c "$KEXT_SRC_DIR/NVDUserClient.cpp" -o "$OBJ_DIR/NVDUserClient.o"

xcrun clang++ "${COMMON_CFLAGS[@]}" -fapple-kext -std=c++17 \
    -c "$KEXT_SRC_DIR/NVDRustShims.cpp" -o "$OBJ_DIR/NVDRustShims.o"

xcrun clang++ "${COMMON_CFLAGS[@]}" -fapple-kext -std=c++17 \
    -c "$KEXT_SRC_DIR/NVDXnuHal.cpp" -o "$OBJ_DIR/NVDXnuHal.o"

xcrun clang "${COMMON_CFLAGS[@]}" \
    -c "$KEXT_SRC_DIR/NVDCore_info.c" -o "$OBJ_DIR/NVDCore_info.o"

echo "==> [3/3] Linking $KEXT_BUNDLE"
xcrun clang++ \
    -arch x86_64 \
    -mkernel \
    -fapple-kext \
    -mmacosx-version-min="$DEPLOY_TARGET" \
    -isysroot "$SDK" \
    -nostdlib \
    -Xlinker -kext \
    -Xlinker -dead_strip \
    "$OBJ_DIR/NVDCore.o" \
    "$OBJ_DIR/NVDUserClient.o" \
    "$OBJ_DIR/NVDRustShims.o" \
    "$OBJ_DIR/NVDXnuHal.o" \
    "$OBJ_DIR/NVDCore_info.o" \
    ${EXTRA_OBJECTS[@]+"${EXTRA_OBJECTS[@]}"} \
    "$RUST_STATICLIB" \
    -lkmod \
    -lkmodc++ \
    "$CC_KEXT_LIB" \
    -o "$KEXT_BIN"

if $EARLY_FIRMWARE; then
    python3 - "$KEXT_BIN" "$FIRMWARE" "$digest" <<'PYTHON'
import hashlib, pathlib, sys
binary, image = [pathlib.Path(path).read_bytes() for path in sys.argv[1:3]]
if hashlib.sha256(image).hexdigest() != sys.argv[3] or binary.count(image) != 1:
    raise SystemExit("error: linked TU10x image differs from the verified input")
print(f"  verified linked TU10x firmware ({len(image)} bytes)")
PYTHON
fi

cp "$KEXT_SRC_DIR/Info.plist" "$KEXT_BUNDLE/Contents/Info.plist"

if [[ -f "$FIRMWARE" ]]; then
    mkdir -p "$RESOURCE_DIR"
    install -m 0644 "$FIRMWARE" "$RESOURCE_DIR/gsp_tu10x.bin"
    echo "==> Bundled firmware: $RESOURCE_DIR/gsp_tu10x.bin"
else
    rm -f "$RESOURCE_DIR/gsp_tu10x.bin"
    echo "==> Firmware resource skipped ($FIRMWARE is missing)"
fi

echo "==> Built: $KEXT_BUNDLE"
file "$KEXT_BIN"

if $VERIFY; then
    echo "==> [verify] Running static checks (no loading)"
    plutil -lint "$KEXT_BUNDLE/Contents/Info.plist"
    [[ "$(plutil -extract IOKitPersonalities.NVDCoreTU106.IOUserClientClass raw \
        "$KEXT_BUNDLE/Contents/Info.plist")" == "NVDUserClient" ]]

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
    echo "  OSBundleLibraries: matches kmutil libraries"

    for TARGET_BIN in "$RUST_STATICLIB" "$KEXT_BIN"; do
        LABEL="$(basename "$TARGET_BIN")"
        DISASM="$TMP_DIR/${LABEL}.disasm"
        otool -tV "$TARGET_BIN" > "$DISASM"
        XMM_COUNT="$(grep -cE '%(x|y|z)mm[0-9]' "$DISASM" || true)"
        MMX_COUNT="$(grep -cE '%mm[0-7]' "$DISASM" || true)"
        RZ_COUNT="$(grep -cE -- '-[0-9a-fx]+\(%rsp\)' "$DISASM" || true)"
        echo "  $LABEL: xmm/ymm/zmm=$XMM_COUNT mmx=$MMX_COUNT redzone_neg_rsp=$RZ_COUNT"
        if [[ "$XMM_COUNT" != "0" || "$MMX_COUNT" != "0" || "$RZ_COUNT" != "0" ]]; then
            echo "FAIL: forbidden vector/red-zone instructions detected in $LABEL" >&2
            exit 1
        fi
    done

    nm "$KEXT_BIN" > "$TMP_DIR/nm_all.txt"
    for SYM in _kmod_info _nvd_rust_probe _nvd_rust_bringup _nvd_rust_stop \
        _nvd_rust_uc_dispatch _nvd_rust_uc_plan _nvd_rust_uc_mapping \
        _nvd_xnu_alloc_zero _nvd_xnu_panic __ZN7NVDCore10gMetaClassE \
        __ZN13NVDUserClient10gMetaClassE; do
        if ! grep -q " $SYM\$" "$TMP_DIR/nm_all.txt"; then
            echo "FAIL: missing expected symbol $SYM in $KEXT_BIN" >&2
            exit 1
        fi
    done
    if ! grep -q '7nv_core8hardware7product' "$TMP_DIR/nm_all.txt"; then
        echo "FAIL: nv-core product table lookup not linked into $KEXT_BIN" >&2
        exit 1
    fi
    echo "==> Static verification PASSED"
fi
