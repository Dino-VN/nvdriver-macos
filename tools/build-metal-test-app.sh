#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
build="${NVD_BUILD:-$HOME/nvd-build}"
driver="$build/NVDMetal.bundle"
app="$build/NVDMetal GPU Test.app"

if [[ ! -f "$driver/Contents/MacOS/NVDMetal" ]]; then
    printf 'Run bash tools/build-metal.sh first to build the driver.\n' >&2
    exit 1
fi

stage="$(mktemp -d "$build/.nvd-metal-app.XXXXXXXX")"
trap 'rm -rf "$stage"' EXIT
bundle="$stage/NVDMetal GPU Test.app"
mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Resources"
ditto "$driver" "$bundle/Contents/Resources/NVDMetal.bundle"
cat > "$bundle/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
    <key>CFBundleIdentifier</key><string>org.nvdriver.MetalTest</string>
    <key>CFBundleName</key><string>NVDMetal GPU Test</string>
    <key>CFBundleExecutable</key><string>NVDMetalTest</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleVersion</key><string>1</string>
    <key>CFBundleShortVersionString</key><string>1.0</string>
</dict></plist>
PLIST
xcrun clang -arch x86_64 -fobjc-arc -Wall -Wextra -O2 \
    "$repo/userspace/metal/NVDMetal/test/nvd_metal_test_app.m" \
    "$repo/userspace/metal/NVDMetal/test/nvd_metal_api_tests.m" \
    "$repo/userspace/metal/NVDMetal/test/nvd_metal_native_demo.m" \
    -framework QuartzCore -framework AppKit -framework Metal -framework IOKit -framework IOSurface -framework CoreImage \
    -o "$bundle/Contents/MacOS/NVDMetalTest"
codesign --force --sign - "$bundle"
codesign --verify --deep --strict "$bundle"
if [[ -e "$app" ]]; then
    mv "$app" "$stage/previous.app"
fi
if ! mv "$bundle" "$app"; then
    if [[ -d "$stage/previous.app" ]]; then mv "$stage/previous.app" "$app"; fi
    exit 1
fi
printf '%s\n' "$app"
