#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
set -euo pipefail
repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
out="${NVD_BUILD:-$HOME/nvd-build}/map-work"
mkdir -p "$out"
xcrun clang++ -std=c++17 -Wall -Wextra -Werror -O2 \
    "$repo/kernel/kext/NVDAccel2/test/NVDMemoryMapTest.cpp" -o "$out/map-test"
"$out/map-test"
