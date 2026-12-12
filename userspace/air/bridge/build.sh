#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
#
# Build libnvd_air.a (Rust), libnvd_air_compiler.a (C AIR->NIR->NAK library),
# and nvd-air2sass (CLI) into $HOME/nvd-build/air. Never touches /Library or uses sudo.

set -euo pipefail

export PATH="$HOME/.cargo/bin:$PATH"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
AIR_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
NVD_BUILD="${NVD_BUILD:-$HOME/nvd-build}"
MESA_SRC="${MESA_SRC:-$HOME/nvd-src/mesa}"
MESA_BUILD="${MESA_BUILD:-$NVD_BUILD/mesa}"
AIR_BUILD="$NVD_BUILD/air"

mkdir -p "$AIR_BUILD"

echo "==> Building Rust staticlib nvd-air..."
CARGO_TARGET_DIR="$AIR_BUILD" cargo build --release --manifest-path "$AIR_DIR/Cargo.toml"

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
cc "${MESA_CFLAGS[@]}" \
   -c "$SCRIPT_DIR/nvd_air_compiler.c" \
   -o "$AIR_BUILD/nvd_air_compiler.o"
ar rcs "$AIR_BUILD/libnvd_air_compiler.a" "$AIR_BUILD/nvd_air_compiler.o"

echo "==> Compiling & linking nvd-air2sass against libnvd_air_compiler.a + Mesa NIR + NAK..."
cc -std=c11 -O2 -g -Wall -Wextra -Wno-unused-parameter \
   -I"$AIR_DIR/include" \
   "$SCRIPT_DIR/nvd_air2sass.c" \
   "$AIR_BUILD/libnvd_air_compiler.a" \
   "$AIR_BUILD/release/libnvd_air.a" \
   "$MESA_BUILD/src/compiler/nir/libnir.a" \
   "$MESA_BUILD/src/compiler/libcompiler.a" \
   "$MESA_BUILD/src/util/libmesa_util.a" \
   "$MESA_BUILD/src/util/libmesa_util_clflush.a" \
   "$MESA_BUILD/src/util/libmesa_util_clflushopt.a" \
   "$MESA_BUILD/src/util/libmesa_util_simd.a" \
   "$MESA_BUILD/src/util/blake3/libblake3.a" \
   "$MESA_BUILD/src/c11/impl/libmesa_util_c11.a" \
   "$MESA_BUILD/src/nouveau/compiler/libnak.a" \
   "$MESA_BUILD/src/nouveau/compiler/libnak_rs.a" \
   "$MESA_BUILD/src/compiler/rust/libcompiler_bindings.a" \
   "$MESA_BUILD/src/compiler/rust/libcompiler_c_helpers.a" \
   "$MESA_BUILD/src/nouveau/headers/libnvidia_headers_c.a" \
   "$MESA_BUILD/src/nouveau/nil/libnil.a" \
   "$MESA_BUILD/src/nouveau/nil/liblibnil_format_table.a" \
   -lm -lz -lpthread \
   -o "$AIR_BUILD/nvd-air2sass"

echo "==> Built: $AIR_BUILD/libnvd_air_compiler.a and $AIR_BUILD/nvd-air2sass"
