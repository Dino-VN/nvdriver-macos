#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# Offline integration check. Read only previously built NVD artifacts.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")"
src="${NVD_BUILD:-$HOME/nvd-build}"
mkdir -p "$HOME/nvd-build/boot-test"
work="$(mktemp -d "$HOME/nvd-build/boot-test/stage.XXXXXX")"
trap 'rm -rf "$work"' EXIT
export NVD_BUILD="$work/build"
unset PKGROOT
mkdir -p "$work/volume" "$NVD_BUILD"/{firmware,early,nvd-smi/release}
for item in NVDCore.kext early/NVDCore.kext NVDFramebuffer.kext NVDAccel.kext \
    NVDMetal.bundle nvd-fwload nvd-smi/release/nvd-smi firmware/gsp_tu10x.bin; do
    cp -Rp "$src/$item" "$NVD_BUILD/$item"
done
if [[ "$(sw_vers -buildVersion)" == 25G342 ]]; then
    cp -Rp "$src/NVDAccel2.kext" "$NVD_BUILD/"
fi

bash stage.sh --no-build --require-firmware
bash stage.sh --no-build --early-firmware
early="$NVD_BUILD/early/pkgroot"
normal="$NVD_BUILD/pkgroot"
binary="Library/Extensions/NVDCore.kext/Contents/MacOS/NVDCore"
if cmp -s "$early/$binary" "$normal/$binary"; then
    echo "early and normal executables should differ" >&2
    exit 1
fi
for root in "$normal" "$early"; do
    bash install.sh --dry-run --force --pkgroot "$root" --volume-root "$work/volume"
done
bash uninstall.sh --dry-run --volume-root "$work/volume"
[[ -z "$(ls -A "$work/volume")" ]]

reject() {
    if bash stage.sh --no-build --early-firmware > "$work/log" 2>&1; then
        echo "unexpected success in negative test: $1" >&2
        exit 1
    fi
    grep -F "$1" "$work/log"
    (cd "$early" && shasum -a 256 -c SHA256SUMS >/dev/null)
}

fw="$NVD_BUILD/firmware/gsp_tu10x.bin"
mv "$fw" "$work/original"
reject 'not found'
printf 'fixture' > "$fw"
reject 'unrecognized TU10x firmware SHA-256'
mv "$work/original" "$fw"
mv "$NVD_BUILD/early/NVDCore.kext" "$work/embedded.kext"
reject 'required build artifact missing'
cp -Rp "$NVD_BUILD/NVDCore.kext" "$NVD_BUILD/early/"
reject 'lacks the matching embedded TU10x image'
echo "PASS: separate stage roots, file-only dry runs and four rejected early firmware inputs"
