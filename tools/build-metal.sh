#!/usr/bin/env bash
set -euo pipefail

# Build NVDMetal.bundle (with in-process AIR->NIR->NAK SM 75 compiler,
# Mesa nil Turing texture layout, Turing QMD v2.2 / GPFIFO pushbuffer encoder,
# and librmapi backend) and the standalone offline host test nvd-metal-test.
#
# Heavy build outputs live on APFS under $NVD_BUILD (default: $HOME/nvd-build).
# This script NEVER installs into /Library/GPUBundles and NEVER uses sudo.

export PATH="$HOME/.cargo/bin:$PATH"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

NVD_BUILD="${NVD_BUILD:-$HOME/nvd-build}"
MESA_SRC="${MESA_SRC:-$HOME/nvd-src/mesa}"
MESA_BUILD="${MESA_BUILD:-$NVD_BUILD/mesa}"
AIR_DIR="$REPO_ROOT/userspace/air"
AIR_BUILD="$NVD_BUILD/air"
RMAPI_DIR="$REPO_ROOT/userspace/rmapi/librmapi"
RMAPI_BUILD="$NVD_BUILD/rmapi"
METAL_SRC_DIR="$REPO_ROOT/userspace/metal/NVDMetal"
OBJ_DIR="$NVD_BUILD/obj/NVDMetal"
BUNDLE_DIR="$NVD_BUILD/NVDMetal.bundle"
BUNDLE_BIN="$BUNDLE_DIR/Contents/MacOS/NVDMetal"
TEST_BIN="$NVD_BUILD/nvd-metal-test"
COMPUTE_BIN="$NVD_BUILD/nvd-metal-compute"

SDK="$(xcrun --show-sdk-path)"
DEPLOY_TARGET="${NVD_MACOSX_DEPLOYMENT_TARGET:-$(xcrun --show-sdk-version)}"

mkdir -p "$OBJ_DIR" "$BUNDLE_DIR/Contents/MacOS"

echo "==> [1/6] Building libnvd_air.a and libnvd_air_compiler.a"
bash "$AIR_DIR/bridge/build.sh"

echo "==> [2/6] Building librmapi.a"
CARGO_TARGET_DIR="$RMAPI_BUILD" cargo build --release --manifest-path "$RMAPI_DIR/Cargo.toml"

COMMON_FLAGS=(
    -arch x86_64
    -O2
    -g
    -mmacosx-version-min="$DEPLOY_TARGET"
    -isysroot "$SDK"
    -I"$METAL_SRC_DIR/include"
    -I"$METAL_SRC_DIR/src"
    -I"$AIR_DIR/include"
    -Wall
    -Wextra
    -Wno-deprecated-declarations
)

MESA_CFLAGS=(
    -I"$MESA_BUILD/include" -I"$MESA_SRC/include"
    -I"$MESA_BUILD/src" -I"$MESA_SRC/src"
    -I"$MESA_BUILD/src/nouveau/nil" -I"$MESA_SRC/src/nouveau/nil"
    -I"$MESA_BUILD/src/util" -I"$MESA_SRC/src/util/format"
    -DHAVE_PTHREAD -DHAVE_ZLIB -DHAVE_UINT128 -DHAVE_STRUCT_TIMESPEC
    -DHAVE_FUNC_ATTRIBUTE_UNUSED -DHAVE_FUNC_ATTRIBUTE_PACKED
    -DHAVE_FUNC_ATTRIBUTE_CONST -DHAVE_FUNC_ATTRIBUTE_FLATTEN
    -D__STDC_CONSTANT_MACROS -D__STDC_FORMAT_MACROS -D__STDC_LIMIT_MACROS
    -DMESA_DEBUG=0 -DALLOW_KCMP -DUSE_GCC_ATOMIC_BUILTINS
    -Wno-unused-parameter -Wno-missing-field-initializers
)

NOUVEAU_HDR_FLAGS=(
    -I"$MESA_SRC/src"
    -I"$MESA_SRC/src/nouveau/headers"
)

OBJC_FLAGS=(
    "${COMMON_FLAGS[@]}"
    -fobjc-arc
    -fobjc-weak
    -Wno-protocol
    -Wno-objc-protocol-property-synthesis
)

echo "==> [3/6] Compiling C backends, Mesa nil layout, and Turing QMD/pushbuf encoders"
xcrun clang "${COMMON_FLAGS[@]}" -std=c11 \
    -c "$METAL_SRC_DIR/src/nvd_mock_backend.c" \
    -o "$OBJ_DIR/nvd_mock_backend.o"

xcrun clang "${COMMON_FLAGS[@]}" "${MESA_CFLAGS[@]}" -std=c11 \
    -c "$METAL_SRC_DIR/src/nvd_nil_layout.c" \
    -o "$OBJ_DIR/nvd_nil_layout.o"

xcrun clang "${COMMON_FLAGS[@]}" "${NOUVEAU_HDR_FLAGS[@]}" -std=c11 \
    -c "$METAL_SRC_DIR/src/nvd_turing_qmd.c" \
    -o "$OBJ_DIR/nvd_turing_qmd.o"

xcrun clang "${COMMON_FLAGS[@]}" "${NOUVEAU_HDR_FLAGS[@]}" -std=c11 \
    -c "$METAL_SRC_DIR/src/nvd_pushbuf.c" \
    -o "$OBJ_DIR/nvd_pushbuf.o"

MME_CFLAGS=(
    "${MESA_CFLAGS[@]}"
    -I"$MESA_BUILD/src/nouveau/headers" -I"$MESA_SRC/src/nouveau/headers"
    -I"$MESA_SRC/src/nouveau/headers/nvidia/classes"
)
MME_OBJECTS=("$OBJ_DIR/nvd_mme.o")
xcrun clang "${COMMON_FLAGS[@]}" "${MME_CFLAGS[@]}" -std=c11 \
    -c "$METAL_SRC_DIR/src/nvd_mme.c" -o "${MME_OBJECTS[0]}"
for src in mme_tu104 mme_tu104_builder mme_tu104_sim mme_fermi mme_fermi_builder mme_fermi_sim mme_sim; do
    obj="$OBJ_DIR/$src.o"
    xcrun clang "${COMMON_FLAGS[@]}" "${MME_CFLAGS[@]}" -std=c11 \
        -c "$MESA_SRC/src/nouveau/mme/$src.c" -o "$obj"
    MME_OBJECTS+=("$obj")
done

xcrun clang "${COMMON_FLAGS[@]}" -std=c11 \
    -c "$METAL_SRC_DIR/src/nvd_rmapi_backend.c" \
    -o "$OBJ_DIR/nvd_rmapi_backend.o"

echo "==> [4/6] Compiling Objective-C NVDMetal plugin sources"
OBJC_SOURCES=(
    NVDMTLDevice.m
    NVDMTLBinaryArchive.m
    NVDMTLCommandQueue.m
    NVDMTLEncoders.m
    NVDMTLResources.m
    NVDMTLHeap.m
    NVDMTLPipeline.m
    NVDMTLArgumentEncoder.m
    NVDMTLIndirectCommandBuffer.m
    NVDMTLIOCommandQueue.m
    NVDMTLCounterSampleBuffer.m
    NVDMTLResidencySet.m
)

OBJ_FILES=(
    "$OBJ_DIR/nvd_mock_backend.o"
    "$OBJ_DIR/nvd_nil_layout.o"
    "$OBJ_DIR/nvd_turing_qmd.o"
    "$OBJ_DIR/nvd_pushbuf.o"
    "$OBJ_DIR/nvd_rmapi_backend.o"
    "${MME_OBJECTS[@]}"
)
for src in "${OBJC_SOURCES[@]}"; do
    obj="$OBJ_DIR/${src%.m}.o"
    xcrun clang "${OBJC_FLAGS[@]}" \
        -c "$METAL_SRC_DIR/src/$src" \
        -o "$obj"
    OBJ_FILES+=("$obj")
done

COMPILER_LIBS=(
    "$AIR_BUILD/libnvd_air_compiler.a"
    "$AIR_BUILD/release/libnvd_air.a"
    "$RMAPI_BUILD/release/librmapi.a"
    "$MESA_BUILD/src/compiler/nir/libnir.a"
    "$MESA_BUILD/src/compiler/libcompiler.a"
    "$MESA_BUILD/src/util/libmesa_util.a"
    "$MESA_BUILD/src/util/libmesa_util_clflush.a"
    "$MESA_BUILD/src/util/libmesa_util_clflushopt.a"
    "$MESA_BUILD/src/util/libmesa_util_simd.a"
    "$MESA_BUILD/src/util/blake3/libblake3.a"
    "$MESA_BUILD/src/c11/impl/libmesa_util_c11.a"
    "$MESA_BUILD/src/nouveau/compiler/libnak.a"
    "$MESA_BUILD/src/nouveau/compiler/libnak_rs.a"
    "$MESA_BUILD/src/compiler/rust/libcompiler_bindings.a"
    "$MESA_BUILD/src/compiler/rust/libcompiler_c_helpers.a"
    "$MESA_BUILD/src/nouveau/headers/libnvidia_headers_c.a"
    "$MESA_BUILD/src/nouveau/nil/libnil.a"
    "$MESA_BUILD/src/nouveau/nil/liblibnil_format_table.a"
)

echo "==> [5/6] Linking and ad-hoc signing $BUNDLE_DIR"
xcrun clang \
    -arch x86_64 \
    -bundle \
    -mmacosx-version-min="$DEPLOY_TARGET" \
    -isysroot "$SDK" \
    "${OBJ_FILES[@]}" \
    "${COMPILER_LIBS[@]}" \
    -lm -lz -lpthread -lcompression \
    -framework Foundation \
    -framework Metal \
    -framework IOKit \
    -framework IOSurface \
    -o "$BUNDLE_BIN"

cp -X "$METAL_SRC_DIR/Info.plist" "$BUNDLE_DIR/Contents/Info.plist"
plutil -lint "$BUNDLE_DIR/Contents/Info.plist"

codesign --force --sign - "$BUNDLE_DIR"
codesign --verify --deep --strict "$BUNDLE_DIR"

echo "==> [6/6] Building host test binary $TEST_BIN"
xcrun clang "${OBJC_FLAGS[@]}" \
    "$METAL_SRC_DIR/test/nvd_metal_test.m" \
    -framework Foundation \
    -framework Metal \
    -framework IOKit \
    -framework MetalPerformanceShaders \
    -o "$TEST_BIN"

xcrun clang "${OBJC_FLAGS[@]}" \
    "$METAL_SRC_DIR/test/nvd_metal_compute.m" \
    -framework Foundation -framework Metal -framework IOKit \
    -o "$COMPUTE_BIN"

xcrun clang "${OBJC_FLAGS[@]}" \
    "$METAL_SRC_DIR/test/nvd_metal_render.m" \
    -framework Foundation -framework Metal -framework IOKit -framework IOSurface \
    -o "$NVD_BUILD/nvd-metal-render"

xcrun clang "${OBJC_FLAGS[@]}" \
    "$METAL_SRC_DIR/test/nvd_metal_graphics_compiler.m" \
    -framework Foundation -framework Metal -framework IOKit \
    -o "$NVD_BUILD/nvd-metal-graphics-compiler"

xcrun clang "${OBJC_FLAGS[@]}" \
    "${NOUVEAU_HDR_FLAGS[@]}" \
    "$METAL_SRC_DIR/test/nvd_metal_triangle.m" \
    -framework Foundation -framework Metal -framework IOKit \
    -o "$NVD_BUILD/nvd-metal-triangle"

if [[ -f "$METAL_SRC_DIR/test/nvd_metal3_test.m" ]]; then
    xcrun clang "${OBJC_FLAGS[@]}" \
        "$METAL_SRC_DIR/test/nvd_metal3_test.m" \
        -lcompression \
        -framework Foundation -framework Metal -framework IOKit \
        -o "$NVD_BUILD/nvd-metal3-test"
fi

if [[ -f "$METAL_SRC_DIR/test/nvd_metal_pipelines_test.m" ]]; then
    xcrun clang "${OBJC_FLAGS[@]}" \
        "$METAL_SRC_DIR/test/nvd_metal_pipelines_test.m" \
        -framework Foundation -framework Metal -framework IOKit -framework MetalPerformanceShaders \
        -o "$NVD_BUILD/nvd-metal-pipelines-test"
fi

echo "==> Build complete:"
echo "    Bundle: $BUNDLE_DIR"
echo "    Test:   $TEST_BIN"
echo "    Compute probe: $COMPUTE_BIN (--offline, --memory-only, --live)"
echo "    Render clear probe: $NVD_BUILD/nvd-metal-render (--offline, --offline-iosurface, --live, --accel2)"
echo "    Run offline: sandbox-exec -p '(version 1) (allow default) (deny iokit-open)' \"$TEST_BIN\" \"$BUNDLE_BIN\""
