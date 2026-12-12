#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
#
# End-to-end offline MSL -> AIR -> NIR -> NAK -> Turing SM 75 SASS verification.
# Runs completely offline under Seatbelt (deny iokit-open); never touches the live GPU,
# never installs bundles, and never invokes sudo.

set -euo pipefail

export PATH="$HOME/.cargo/bin:$PATH"

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
NVD_BUILD="${NVD_BUILD:-$HOME/nvd-build}"
AIR_TESTS="$NVD_BUILD/air-tests"
AIR_BUILD="$NVD_BUILD/air"
BUNDLE_BIN="$NVD_BUILD/NVDMetal.bundle/Contents/MacOS/NVDMetal"
SANDBOX='(version 1) (allow default) (deny iokit-open)'

mkdir -p "$AIR_TESTS"

if [ ! -f "$BUNDLE_BIN" ]; then
    echo "ERROR: $BUNDLE_BIN not found. Build it first with: bash tools/build-metal.sh" >&2
    exit 1
fi

echo "==> [1/5] Build offline MSL->AIR dumper ($AIR_TESTS/nvd-msl2air)"
clang -fobjc-arc -Wall -Wextra -Werror \
    -framework Foundation -framework Metal -framework IOKit \
    "$REPO_ROOT/userspace/air/tools/nvd_msl2air.m" \
    -o "$AIR_TESTS/nvd-msl2air"

echo "==> [2/5] Compile real MSL compute kernels to AIR bitcode under (deny iokit-open)"
cat > "$AIR_TESTS/vec_add.metal" << 'EOF'
#include <metal_stdlib>
using namespace metal;
kernel void vec_add(device const float *a [[buffer(0)]],
                    device const float *b [[buffer(1)]],
                    device float *out [[buffer(2)]],
                    uint gid [[thread_position_in_grid]]) {
    out[gid] = a[gid] + b[gid];
}
EOF

cat > "$AIR_TESTS/saxpy.metal" << 'EOF'
#include <metal_stdlib>
using namespace metal;
kernel void saxpy(device const float *a [[buffer(0)]],
                  device const float *b [[buffer(1)]],
                  device float *out [[buffer(2)]],
                  constant float &scale [[buffer(3)]],
                  uint gid [[thread_position_in_grid]]) {
    out[gid] = a[gid] * scale + b[gid];
}
EOF

cat > "$AIR_TESTS/int_cond.metal" << 'EOF'
#include <metal_stdlib>
using namespace metal;
kernel void int_cond(device const uint *a [[buffer(0)]],
                     device const uint *b [[buffer(1)]],
                     device uint *out [[buffer(2)]],
                     constant uint &n [[buffer(3)]],
                     uint gid [[thread_position_in_grid]]) {
    if (gid < n) {
        out[gid] = a[gid] * 3u + b[gid];
    }
}
EOF

cat > "$AIR_TESTS/barrier_vec3.metal" << 'EOF'
#include <metal_stdlib>
using namespace metal;
kernel void barrier_vec3(device float *out [[buffer(0)]],
                         uint3 gid [[thread_position_in_grid]]) {
    threadgroup_barrier(mem_flags::mem_threadgroup);
    out[gid.x] = float(gid.x + gid.y);
}
EOF

cat > "$AIR_TESTS/reduce_sum.metal" << 'EOF'
#include <metal_stdlib>
using namespace metal;
kernel void reduce_sum(device const float *in [[buffer(0)]],
                       device float *out [[buffer(1)]],
                       uint3 gid [[thread_position_in_grid]],
                       uint lid [[thread_index_in_threadgroup]],
                       uint3 group [[threadgroup_position_in_grid]],
                       uint3 size [[threads_per_threadgroup]]) {
    threadgroup float scratch[64];
    scratch[lid] = in[gid.x];
    threadgroup_barrier(mem_flags::mem_threadgroup);
    for (uint stride = size.x >> 1; stride > 0; stride >>= 1) {
        if (lid < stride)
            scratch[lid] += scratch[lid + stride];
        threadgroup_barrier(mem_flags::mem_threadgroup);
    }
    if (lid == 0)
        out[group.x] = scratch[0];
}
EOF

cat > "$AIR_TESTS/vec4_madd.metal" << 'EOF'
#include <metal_stdlib>
using namespace metal;
kernel void vec4_madd(device const float4 *a [[buffer(0)]],
                      device const float4 *b [[buffer(1)]],
                      device const float4 *c [[buffer(2)]],
                      device float4 *out [[buffer(3)]],
                      uint i [[thread_position_in_grid]]) {
    out[i] = a[i] * b[i] + c[i];
}
EOF

cat > "$AIR_TESTS/math_trig.metal" << 'EOF'
#include <metal_stdlib>
using namespace metal;
kernel void math_trig(device const float *in [[buffer(0)]],
                      device float *out [[buffer(1)]],
                      uint i [[thread_position_in_grid]]) {
    float x = in[i];
    float r = fast::sqrt(abs(x) + 1.0f);
    out[i] = clamp(fma(fast::sin(x), fast::cos(x), r), -2.0f, 2.0f);
}
EOF

cat > "$AIR_TESTS/flow_phi.metal" << 'EOF'
#include <metal_stdlib>
using namespace metal;
kernel void flow_phi(device const uint *in [[buffer(0)]],
                     device uint *out [[buffer(1)]],
                     uint i [[thread_position_in_grid]]) {
    uint base = 3u * i;
    uint a = in[base], b = in[base + 1], count = in[base + 2];
    while (count != 0) {
        uint next;
        if (a < b) {
            next = in[a & 31u];
            out[base] = next;
        } else {
            next = in[b & 31u] + a;
            out[base + 1] = next;
        }
        a = b;
        b = next;
        --count;
    }
    out[base + 2] = a + b;
}
EOF

cat > "$AIR_TESTS/threadgroup_args.metal" << 'EOF'
#include <metal_stdlib>
using namespace metal;
kernel void threadgroup_args(device const uint *in [[buffer(0)]],
                             device uint *out [[buffer(1)]],
                             threadgroup uint *scratch [[threadgroup(0)]],
                             threadgroup uint4 *vectors [[threadgroup(2)]],
                             uint lid [[thread_position_in_threadgroup]]) {
    scratch[lid] = in[lid];
    vectors[lid] = uint4(in[64 + lid]);
    threadgroup_barrier(mem_flags::mem_threadgroup);
    out[lid] = scratch[lid ^ 1u] + vectors[lid ^ 1u].x;
}
EOF

cat > "$AIR_TESTS/vector_ops.metal" << 'EOF'
#include <metal_stdlib>
using namespace metal;
kernel void vector_ops(device const int4 *in [[buffer(0)]],
                       device int4 *out [[buffer(1)]],
                       uint i [[thread_position_in_grid]]) {
    int4 x = in[i].wzyx + int4(1, 2, 3, 4);
    x[i & 3u] = abs(x[(i >> 2) & 3u]);
    out[i] = clamp(x, int4(-8), int4(8));
}
EOF

cat > "$AIR_TESTS/local_array.metal" << 'EOF'
#include <metal_stdlib>
using namespace metal;
kernel void local_array(device const uint *in [[buffer(0)]],
                        device uint *out [[buffer(1)]],
                        uint i [[thread_position_in_grid]]) {
    uint values[8];
    for (uint j = 0; j < 8; ++j)
        values[j] = in[i + j];
    out[i] = values[i & 7u];
}
EOF

cat > "$AIR_TESTS/math_vectors.metal" << 'EOF'
#include <metal_stdlib>
using namespace metal;
kernel void math_vectors(device const float4 *in [[buffer(0)]],
                         device const uint4 *ui [[buffer(1)]],
                         device const int4 *si [[buffer(2)]],
                         device float *out [[buffer(3)]],
                         uint i [[thread_position_in_grid]]) {
    float4 x = in[i], y = in[i + 1];
    float4 u = min(max(x, y), x + 1.0f);
    uint4 a = min(ui[i], ui[i + 1]);
    int4 b = max(si[i], si[i + 1]);
    out[i] = dot(u, fast::rsqrt(abs(y) + 1.0f)) + float(a.x) + float(b.y);
}
EOF

for k in vec_add saxpy int_cond barrier_vec3 reduce_sum vec4_madd math_trig \
         flow_phi threadgroup_args vector_ops local_array math_vectors; do
    sandbox-exec -p "$SANDBOX" "$AIR_TESTS/nvd-msl2air" \
        "$BUNDLE_BIN" "$AIR_TESTS/$k.metal" "$k" "$AIR_TESTS/$k.air"
done

echo "==> [3/5] Run Rust unit tests for userspace/air (nvd-air)"
CARGO_TARGET_DIR="$AIR_BUILD" cargo test --manifest-path "$REPO_ROOT/userspace/air/Cargo.toml"

echo "==> [4/5] Build nvd-air2sass (libnvd_air.a + Mesa NIR + NAK)"
bash "$REPO_ROOT/userspace/air/bridge/build.sh"

echo "==> [5/5] Compile AIR -> NIR -> NAK -> SM 75 SASS and verify outputs"
verify_kernel() {
    local name="$1"
    shift
    local air_file="$AIR_TESTS/$name.air"
    local sass_file="$AIR_TESTS/$name.sass"
    local nak_file="$AIR_TESTS/$name.nak"
    local log_file="$AIR_TESTS/$name.log"
    local -a opts=("$name" --dump-air --dump-nir)
    while [[ ${1:-} == --threadgroup-bytes=* ]]; do
        opts+=("$1")
        shift
    done

    if ! sandbox-exec -p "$SANDBOX" "$AIR_BUILD/nvd-air2sass" \
        "$air_file" "$sass_file" "${opts[@]}" > "$nak_file" 2> "$log_file"; then
        cat "$log_file" >&2
        exit 1
    fi

    local sass_size
    sass_size=$(stat -f '%z' "$sass_file")
    if [ "$sass_size" -le 0 ] || [ $((sass_size % 16)) -ne 0 ]; then
        echo "FAIL: $name produced invalid SASS size $sass_size" >&2
        exit 1
    fi

    for pattern in "$@"; do
        if ! grep -q "$pattern" "$nak_file" "$log_file"; then
            echo "FAIL: $name missing expected pattern '$pattern'" >&2
            cat "$log_file" >&2
            cat "$nak_file" >&2
            exit 1
        fi
    done

    local summary
    summary=$(grep '^sm_75,' "$log_file")
    echo "  PASS $name: $summary"
}

verify_kernel vec_add \
    "arg\[0\] 'a' (float): \[\[buffer(0)\]\]" \
    "arg\[1\] 'b' (float): \[\[buffer(1)\]\]" \
    "arg\[2\] 'out' (float): \[\[buffer(2)\]\]" \
    "ld\.global\.a64" \
    "fadd" \
    "st\.global\.a64"

verify_kernel saxpy \
    "arg\[3\] 'scale' (float): \[\[buffer(3)\]\] addrspace=2" \
    "ld\.global\.a64" \
    "ffma" \
    "st\.global\.a64"

verify_kernel int_cond \
    "arg\[3\] 'n' (uint): \[\[buffer(3)\]\] addrspace=2" \
    "isetp\.lt\.u32" \
    "imad" \
    "ld\.global\.a64" \
    "st\.global\.a64"

verify_kernel barrier_vec3 \
    "arg\[0\] 'out' (float): \[\[buffer(0)\]\]" \
    "bar\.sync" \
    "i2f\.f32\.u32" \
    "st\.global\.a64"

verify_kernel reduce_sum \
    'phi i32' 'load_shared' 'store_shared' \
    'ld\.shared' 'st\.shared' 'bar\.sync' '256 B shared'

verify_kernel vec4_madd \
    'ld\.global\.a64\.[^ ]*\.b128' 'ffma' 'st\.global\.a64\.[^ ]*\.b128'

verify_kernel math_trig \
    'mufu\.sin' 'mufu\.cos' 'mufu\.sqrt' 'ffma' 'fmnmx'

verify_kernel flow_phi 'phi i32' 'loop {' 'bra'

verify_kernel threadgroup_args --threadgroup-bytes=0:260 --threadgroup-bytes=2:1024 \
    '\[\[threadgroup(0)\]\]' '\[\[threadgroup(2)\]\]' \
    'ld\.shared' 'st\.shared' 'bar\.sync' '1296 B shared'

verify_kernel vector_ops 'shufflevector' 'extractelement' 'insertelement' \
    'imnmx\.i32' 'st\.global\.a64\.[^ ]*\.b128'

verify_kernel local_array 'alloca \[8 x i32\]' \
    'ld\.local' 'st\.local' '32 B scratch/thread'

verify_kernel math_vectors 'air\.dot\.v4f32' 'mufu\.rsq' 'fmnmx' 'imnmx\.u32' 'imnmx\.i32'

if sandbox-exec -p "$SANDBOX" "$AIR_BUILD/nvd-air2sass" \
    "$AIR_TESTS/threadgroup_args.air" "$AIR_TESTS/threadgroup_missing.sass" threadgroup_args \
    --threadgroup-bytes=0:260 > "$AIR_TESTS/threadgroup_missing.log" 2>&1; then
    echo 'FAIL: threadgroup_args compiled without the length for [[threadgroup(2)]]' >&2
    exit 1
fi
grep -Fq 'missing byte length for [[threadgroup(2)]]' "$AIR_TESTS/threadgroup_missing.log"
echo '  PASS threadgroup_args rejects a missing allocation length'

echo "PASS: all offline MSL -> AIR -> NIR -> NAK -> SM 75 SASS tests succeeded!"
