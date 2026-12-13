#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
#
# Build libnvd_air.a (Rust), libnvd_air_compiler.a (C API + Mesa shim),
# and nvd-air2sass (CLI) into $HOME/nvd-build/air. Never touches /Library or uses sudo.

set -euo pipefail

export PATH="$HOME/.cargo/bin:$PATH"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
AIR_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
NVD_BUILD="${NVD_BUILD:-$HOME/nvd-build}"
MESA_SRC="${MESA_SRC:-$HOME/nvd-src/mesa}"
MESA_BUILD="${MESA_BUILD:-$NVD_BUILD/mesa}"
AIR_BUILD="${AIR_BUILD:-$NVD_BUILD/air}"

mkdir -p "$AIR_BUILD"

echo "==> Building Rust staticlib nvd-air..."
CARGO_TARGET_DIR="$AIR_BUILD" cargo build --offline --release --features mesa --manifest-path "$AIR_DIR/Cargo.toml"

MESA_CFLAGS=(
   -std=c11 -O2 -g -Wall -Wextra -Wno-unused-parameter -Wno-missing-field-initializers
   -I"$AIR_DIR/include"
   -I"$MESA_BUILD/include" -I"$MESA_SRC/include"
   -I"$MESA_BUILD/src" -I"$MESA_SRC/src"
   -I"$MESA_BUILD/src/compiler" -I"$MESA_SRC/src/compiler"
   -I"$MESA_BUILD/src/compiler/nir" -I"$MESA_SRC/src/compiler/nir"
   -I"$MESA_BUILD/src/nouveau/compiler" -I"$MESA_SRC/src/nouveau/compiler"
   -I"$MESA_BUILD/src/nouveau/nil" -I"$MESA_SRC/src/nouveau/nil"
   -I"$MESA_BUILD/src/util" -I"$MESA_BUILD/src/util/format"
   -DHAVE_PTHREAD -DHAVE_ZLIB -DHAVE_UINT128 -DHAVE_STRUCT_TIMESPEC
   -DHAVE_FUNC_ATTRIBUTE_UNUSED -DHAVE_FUNC_ATTRIBUTE_PACKED
   -DHAVE_FUNC_ATTRIBUTE_CONST -DHAVE_FUNC_ATTRIBUTE_FLATTEN
   -D__STDC_CONSTANT_MACROS -D__STDC_FORMAT_MACROS -D__STDC_LIMIT_MACROS
   -DMESA_DEBUG=0 -DALLOW_KCMP -DUSE_GCC_ATOMIC_BUILTINS
   -Wno-error=padded -Wno-padded
)

echo "==> Building static library libnvd_air_compiler.a..."
cc -std=c11 -O2 -g -Wall -Wextra -Werror -I"$AIR_DIR/include" \
   -c "$SCRIPT_DIR/nvd_air_compiler.c" \
   -o "$AIR_BUILD/nvd_air_compiler.o"
cc "${MESA_CFLAGS[@]}" -Werror \
   -c "$SCRIPT_DIR/nvd_nir_shim.c" \
   -o "$AIR_BUILD/nvd_nir_shim.o"
ar rcs "$AIR_BUILD/libnvd_air_compiler.a" "$AIR_BUILD/nvd_air_compiler.o" "$AIR_BUILD/nvd_nir_shim.o"

MESA_LIBS=(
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

echo "==> Compiling & linking nvd-air2sass against libnvd_air_compiler.a + Mesa NIR + NAK..."
cc -std=c11 -O2 -g -Wall -Wextra -Wno-unused-parameter \
   -I"$AIR_DIR/include" \
   "$SCRIPT_DIR/nvd_air2sass.c" \
   "$AIR_BUILD/libnvd_air_compiler.a" \
   "$AIR_BUILD/release/libnvd_air.a" \
   "${MESA_LIBS[@]}" \
   -lm -lz -lpthread \
   -o "$AIR_BUILD/nvd-air2sass"

echo "==> Built: $AIR_BUILD/libnvd_air_compiler.a and $AIR_BUILD/nvd-air2sass"

# Keep ordinary Cargo builds independent of Mesa. Run the linked Rust tests
# explicitly with bash userspace/air/bridge/build.sh --test-nir.
if [[ "${1:-}" == --test-nir ]]; then
   link_args=()
   for lib in "$AIR_BUILD/libnvd_air_compiler.a" "${MESA_LIBS[@]}"; do
      link_args+=(-C "link-arg=$lib")
   done
   rustc --edition=2021 --test "$AIR_DIR/tools/nir_smoke.rs" \
      --extern "nvd_air=$AIR_BUILD/release/libnvd_air.rlib" \
      "${link_args[@]}" -l m -l z -l pthread -o "$AIR_BUILD/nir-smoke"
   "$AIR_BUILD/nir-smoke" --nocapture
fi

# Captures are local build products, so this is separate from --test-nir.
if [[ "${1:-}" == --test-air ]]; then
   # Capture only our own MSL with the offline bundle. Deny IOKit opens.
   capture="$NVD_BUILD/air-tests/nvd-msl2air"
   bundle="$NVD_BUILD/NVDMetal.bundle/Contents/MacOS/NVDMetal"
   if [[ -x "$capture" && -f "$bundle" ]]; then
      sandbox-exec -p '(version 1) (allow default) (deny iokit-open)' \
         "$capture" "$bundle" "$AIR_DIR/tools/vertex_smoke.metal" vertex_fetch "$AIR_BUILD/vertex_fetch.air"
      for shader in texture_compute texture_fragment; do
         sandbox-exec -p '(version 1) (allow default) (deny iokit-open)' \
            "$capture" "$bundle" "$AIR_DIR/tools/texture_smoke.metal" \
            "$shader" "$AIR_BUILD/$shader.air"
      done
      for shader in builtin_fragment builtin_math builtin_pack builtin_half switch_fragment; do
         sandbox-exec -p '(version 1) (allow default) (deny iokit-open)' \
            "$capture" "$bundle" "$AIR_DIR/tools/builtin_smoke.metal" \
            "$shader" "$AIR_BUILD/$shader.air"
      done
      for shader in prefixPrimary_f prefixSecondary_f prefixTertiary_f postfixPrimary_f; do
         sandbox-exec -p '(version 1) (allow default) (deny iokit-open)' \
            "$capture" "$bundle" "$AIR_DIR/tools/mps_ndarray_io.metal" \
            "$shader" "$AIR_BUILD/mps_${shader}.air"
      done
      for shader in msl32_simd_quad msl32_atomics msl32_bf16_math msl32_textures_bindless msl32_frag_lod msl32_object msl32_mesh; do
         sandbox-exec -p '(version 1) (allow default) (deny iokit-open)' \
            "$capture" "$bundle" "$AIR_DIR/tools/msl32_smoke.metal" \
            "$shader" "$AIR_BUILD/$shader.air"
      done
   fi
   cc -std=c11 -O2 -Wall -Wextra -Werror -I"$AIR_DIR/include" \
      "$AIR_DIR/tools/compiler_smoke.c" \
      "$AIR_BUILD/libnvd_air_compiler.a" "$AIR_BUILD/release/libnvd_air.a" \
      "${MESA_LIBS[@]}" -lm -lz -lpthread -o "$AIR_BUILD/compiler-smoke"
   "$AIR_BUILD/compiler-smoke" "$NVD_BUILD" "$AIR_BUILD"
fi
