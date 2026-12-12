#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
#
# Clean-room staging script for nvdriver-macos.
# Builds (unless --no-build) and stages a self-contained pkgroot on APFS under
# $HOME/nvd-build/pkgroot/ with SHA256SUMS covering every staged file.
#
# Hardware safety: NEVER uses sudo, NEVER touches /Library/ or /usr/local/,
# and NEVER loads or opens the live GPU.

set -euo pipefail

export PATH="$HOME/.cargo/bin:$PATH"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
NVD_BUILD="${NVD_BUILD:-$HOME/nvd-build}"
FIRMWARE="$NVD_BUILD/firmware/gsp_tu10x.bin"

DO_BUILD=true
REQUIRE_FIRMWARE=false
EARLY_FIRMWARE=false

usage() {
    cat <<'EOF'
Usage: bash package/stage.sh [options]

Options:
  --no-build          Skip rebuilding kexts, NVDMetal.bundle, and nvd-smi
                      (stage existing artifacts from $NVD_BUILD)
  --require-firmware  Fail if $NVD_BUILD/firmware/gsp_tu10x.bin is missing
  --early-firmware    Require pinned firmware in the early NVDCore executable
                      (default output: $NVD_BUILD/early/pkgroot)
  -h, --help          Show this help message

Environment:
  NVD_BUILD           APFS build directory (default: $HOME/nvd-build)
  PKGROOT             Staging output directory (default: $NVD_BUILD/pkgroot)
EOF
}

for arg in "$@"; do
    case "$arg" in
        --no-build) DO_BUILD=false ;;
        --require-firmware) REQUIRE_FIRMWARE=true ;;
        --early-firmware) EARLY_FIRMWARE=true; REQUIRE_FIRMWARE=true ;;
        -h|--help) usage; exit 0 ;;
        *)
            echo "error: unknown argument: $arg" >&2
            usage >&2
            exit 2
            ;;
    esac
done

CORE_BUILD="$NVD_BUILD"
if $EARLY_FIRMWARE; then
    CORE_BUILD="$NVD_BUILD/early"
fi
OUTPUT="${PKGROOT:-$CORE_BUILD/pkgroot}"
OUTPUT="${OUTPUT%/}"
if [[ -z "$OUTPUT" || -L "$OUTPUT" || ( -e "$OUTPUT" && ! -d "$OUTPUT" ) ]]; then
    echo "error: invalid staging destination: $OUTPUT" >&2
    exit 1
fi
if [[ -d "$OUTPUT" && ! -f "$OUTPUT/SHA256SUMS" && -n "$(ls -A "$OUTPUT")" ]]; then
    echo "error: expected empty or previously staged directory: $OUTPUT" >&2
    exit 1
fi

if $REQUIRE_FIRMWARE && [[ ! -f "$FIRMWARE" ]]; then
    echo "error: $FIRMWARE not found. Run: bash tools/fetch-firmware.sh" >&2
    exit 1
fi

# NVDAccel2 uses private family slots measured on this exact OS build.
# Never pick up a previous host's kext just because it exists in NVD_BUILD.
WITH_ACCEL2=false
if [[ "$(sw_vers -buildVersion)" == 25G342 ]]; then
    WITH_ACCEL2=true
fi

if $DO_BUILD; then
    echo "==> [1/6] Building NVDCore.kext"
    if $EARLY_FIRMWARE; then
        bash "$REPO_ROOT/tools/build-kext.sh" --early-firmware --verify
    else
        bash "$REPO_ROOT/tools/build-kext.sh"
    fi

    echo "==> [2/6] Building NVDFramebuffer.kext"
    bash "$REPO_ROOT/tools/build-fb-kext.sh"

    echo "==> [3/6] Building NVDAccel.kext"
    bash "$REPO_ROOT/tools/build-accel-kext.sh"

    if $WITH_ACCEL2; then
        echo "==> Building and verifying NVDAccel2.kext"
        bash "$REPO_ROOT/tools/build-accel2-kext.sh" --verify
    fi

    echo "==> [4/6] Building NVDMetal.bundle"
    bash "$REPO_ROOT/tools/build-metal.sh"

    echo "==> [5/6] Building nvd-smi (release)"
    CARGO_TARGET_DIR="$NVD_BUILD/nvd-smi" \
        cargo build --release --manifest-path "$REPO_ROOT/userspace/tools/nvd-smi/Cargo.toml"

    echo "==> [6/6] Building nvd-fwload"
    xcrun clang -Wall -Wextra -Werror -O2 \
        "$REPO_ROOT/userspace/tools/nvd-fwload/nvd_fwload.c" \
        -framework IOKit -framework CoreFoundation \
        -o "$NVD_BUILD/nvd-fwload"
else
    echo "==> Skipping build (--no-build); staging existing artifacts from $NVD_BUILD"
fi

NVDCORE_SRC="$CORE_BUILD/NVDCore.kext"
NVDFB_SRC="$NVD_BUILD/NVDFramebuffer.kext"
NVDACCEL_SRC="$NVD_BUILD/NVDAccel.kext"
NVDACCEL2_SRC="$NVD_BUILD/NVDAccel2.kext"
NVDMETAL_SRC="$NVD_BUILD/NVDMetal.bundle"
NVDSMI_SRC="$NVD_BUILD/nvd-smi/release/nvd-smi"
NVDFWLOAD_SRC="$NVD_BUILD/nvd-fwload"

for req in "$NVDCORE_SRC" "$NVDFB_SRC" "$NVDACCEL_SRC" "$NVDMETAL_SRC" "$NVDSMI_SRC" "$NVDFWLOAD_SRC"; do
    if [[ ! -e "$req" ]]; then
        echo "error: required build artifact missing: $req" >&2
        echo "       Run without --no-build to build all components." >&2
        exit 1
    fi
done

if $WITH_ACCEL2 && [[ ! -f "$NVDACCEL2_SRC/Contents/MacOS/NVDAccel2" ]]; then
    echo "error: NVDAccel2 missing for 25G342. Run without --no-build." >&2
    exit 1
fi

echo "==> Staging pkgroot for $OUTPUT"
mkdir -p "$(dirname "$OUTPUT")"
WORK="$(mktemp -d "$OUTPUT.stage.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
PKGROOT="$WORK/pkgroot"
mkdir -p \
    "$PKGROOT/Library/Extensions" \
    "$PKGROOT/Library/GPUBundles" \
    "$PKGROOT/usr/local/bin"

cp -Rp "$NVDCORE_SRC" "$PKGROOT/Library/Extensions/NVDCore.kext"
cp -Rp "$NVDFB_SRC" "$PKGROOT/Library/Extensions/NVDFramebuffer.kext"
cp -Rp "$NVDACCEL_SRC" "$PKGROOT/Library/Extensions/NVDAccel.kext"
if $WITH_ACCEL2; then
    cp -Rp "$NVDACCEL2_SRC" "$PKGROOT/Library/Extensions/NVDAccel2.kext"
    echo "    Staged NVDAccel2.kext for 25G342"
fi
cp -Rp "$NVDMETAL_SRC" "$PKGROOT/Library/GPUBundles/NVDMetal.bundle"
install -m 0755 "$NVDSMI_SRC" "$PKGROOT/usr/local/bin/nvd-smi"
install -m 0755 "$NVDFWLOAD_SRC" "$PKGROOT/usr/local/bin/nvd-fwload"

if [[ -n "$(find "$PKGROOT" -type l -print -quit)" ]]; then
    echo "error: symlink in staged NVD artifacts" >&2
    exit 1
fi

# Ensure gsp_tu10x.bin is bundled inside NVDCore.kext/Contents/Resources/ if present
FW_DEST="$PKGROOT/Library/Extensions/NVDCore.kext/Contents/Resources/gsp_tu10x.bin"
if [[ -f "$FIRMWARE" ]]; then
    mkdir -p "$(dirname "$FW_DEST")"
    install -m 0644 "$FIRMWARE" "$FW_DEST"
    echo "    Bundled firmware: NVDCore.kext/Contents/Resources/gsp_tu10x.bin"
else
    rm -f "$FW_DEST"
    echo "    WARNING: $FIRMWARE not found; NVDCore.kext staged WITHOUT gsp_tu10x.bin."
    echo "             Run 'bash tools/fetch-firmware.sh && bash package/stage.sh' before live GSP-RM bring-up."
fi

# A relink can leave an old _CodeSignature directory alongside an unsigned
# Mach-O. Seal the staged copies after adding firmware and before hashing.
for bundle in "$PKGROOT"/Library/Extensions/NVD*.kext "$PKGROOT/Library/GPUBundles/NVDMetal.bundle"; do
    if ! codesign --verify --deep --strict "$bundle" >/dev/null 2>&1; then
        codesign --force --sign - "$bundle"
    fi
    codesign --verify --deep --strict "$bundle"
    echo "    Verified codesign: ${bundle#"$PKGROOT"/}"
done

# Also verify --no-build inputs after signing, using the complete image
# hashes from docs/FIRMWARE.md §2 and kernel/kext/NVDCore/NVDEarlyFirmware.s.
if $EARLY_FIRMWARE; then
    python3 -I - "$PKGROOT/Library/Extensions/NVDCore.kext/Contents/MacOS/NVDCore" "$FW_DEST" <<'PY'
import hashlib, pathlib, subprocess, sys
binary, image = (pathlib.Path(p).read_bytes() for p in sys.argv[1:])
digest = hashlib.sha256(image).hexdigest()
if digest not in {
    "369602eb3c63a398c0532052317938389a3d29e0f5660179dd15b47cda177df2",
    "92dcc3062da0f452cddbeba97cab1ab89f4b8aec90a5df704d5fdea73665aab9",
}:
    raise SystemExit("error: unrecognized TU10x firmware SHA-256")
symbols = subprocess.check_output(["nm", "-U", sys.argv[1]], text=True).split()
if not {"_nvd_early_firmware", "_nvd_early_firmware_size"}.issubset(symbols) or binary.count(image) != 1:
    raise SystemExit("error: early NVDCore lacks the matching embedded TU10x image")
print(f"    Verified embedded TU10x image ({len(image)} bytes, SHA-256 {digest})")
PY
fi

# Generate deterministic SHA256SUMS for every staged file
echo "==> Generating SHA256SUMS"
(
    cd "$PKGROOT"
    LC_ALL=C find . -type f ! -name 'SHA256SUMS' | sed 's|^\./||' | LC_ALL=C sort | while IFS= read -r relpath; do
        shasum -a 256 "$relpath"
    done > SHA256SUMS
)

echo "==> Verifying SHA256SUMS inside $PKGROOT"
(
    cd "$PKGROOT"
    shasum -a 256 -c SHA256SUMS
)

FILE_COUNT="$(wc -l < "$PKGROOT/SHA256SUMS" | tr -d ' ')"
if [[ -d "$OUTPUT" ]]; then
    PREVIOUS="$(mktemp -d "$OUTPUT.previous.XXXXXX")"
    mv "$OUTPUT" "$PREVIOUS/pkgroot"
    echo "    Previous output preserved in $PREVIOUS/pkgroot"
    if ! mv "$PKGROOT" "$OUTPUT"; then
        mv "$PREVIOUS/pkgroot" "$OUTPUT"
        exit 1
    fi
else
    mv "$PKGROOT" "$OUTPUT"
fi
echo ""
echo "PASS: Staged $FILE_COUNT files into $OUTPUT"
echo "      Manifest: $OUTPUT/SHA256SUMS"
printf '      Next (dry-run): bash package/install.sh --dry-run --pkgroot %q\n' "$OUTPUT"
