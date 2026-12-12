#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# Host doubles and pure helpers only. No IOKit or GPU access.
set -euo pipefail
repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
out="${NVD_BUILD:-$HOME/nvd-build}/ioaccel2-tests"
mkdir -p "$out"
for src in NVDAccel2/test/NVDResourceTest.cpp NVDAccel2/test/NVDBackingPagesTest.cpp \
           NVDAccel2/test/NVDSurfaceImportTest.cpp NVDFramebuffer/test_display.cpp; do
    bin="$out/$(basename "$src" .cpp)"
    xcrun clang++ -std=c++17 -O2 -Wall -Wextra -Werror "$repo/kernel/kext/$src" -o "$bin"
    "$bin"
done
bash "$repo/tools/test-accel2-map.sh"
python3 "$repo/tools/check-desktop.py" --self-test
