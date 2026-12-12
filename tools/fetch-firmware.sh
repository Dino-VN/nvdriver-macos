#!/usr/bin/env bash
set -euo pipefail

# Download and strictly verify NVIDIA TU10x GSP-RM firmware (gsp_tu10x.bin)
# from https://github.com/nvdriver/nvdriver-firmware into APFS $HOME/nvd-build/firmware/.
# Never uses sudo and never writes to /Library/ or system directories.

DEFAULT_VERSION="580.178.04"
VERSION="$DEFAULT_VERSION"
FORCE=0

usage() {
    cat <<'EOF'
Usage: bash tools/fetch-firmware.sh [--version 580.178.04|580.196.07] [--force]

Downloads the x86_64 nvdriver-firmware release archive, verifies the archive
SHA-256, manifest JSON SHA-256, and extracted gsp_tu10x.bin SHA-256 + byte size,
and installs the verified blob to:
  $NVD_BUILD/firmware/gsp_tu10x.bin (default: $HOME/nvd-build/firmware/gsp_tu10x.bin)
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --version)
            [[ $# -ge 2 ]] || { echo "error: --version requires an argument" >&2; exit 2; }
            VERSION="$2"
            shift 2
            ;;
        --force)
            FORCE=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "error: unknown option: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

# Pinned metadata from https://github.com/nvdriver/nvdriver-firmware/releases
case "$VERSION" in
    580.178.04)
        ARCHIVE_SHA256="90fb51959d7363dc9f6c9d2944a9a5f1e648b674ccd7b88a1b1649ff3bcc1919"
        ARCHIVE_SIZE="81649171"
        MANIFEST_SHA256="1b7531a1369ad472f0be669029830b4fde87be07b61ff8cf26dbc206e4d5947a"
        MANIFEST_SIZE="92414"
        TU10X_SHA256="369602eb3c63a398c0532052317938389a3d29e0f5660179dd15b47cda177df2"
        TU10X_SIZE="30483544"
        ;;
    580.196.07)
        ARCHIVE_SHA256="ca28e5f47b7ef83f2af81018666a87d813cb7d075fd44649723a6e3b438dcca5"
        ARCHIVE_SIZE="81617351"
        MANIFEST_SHA256="f64f2971cd71e05e263f38b827e104230fd71ee8ce7b560a8f602611167e9b61"
        MANIFEST_SIZE="92414"
        TU10X_SHA256="92dcc3062da0f452cddbeba97cab1ab89f4b8aec90a5df704d5fdea73665aab9"
        TU10X_SIZE="30499928"
        ;;
    *)
        echo "error: unsupported firmware version '$VERSION' (supported: 580.178.04, 580.196.07)" >&2
        exit 2
        ;;
esac

NVD_BUILD="${NVD_BUILD:-$HOME/nvd-build}"
mkdir -p "$NVD_BUILD"
NVD_BUILD="$(cd "$NVD_BUILD" && pwd)"
FW_DIR="${NVD_FW_DIR:-$NVD_BUILD/firmware}"
CACHE_DIR="$NVD_BUILD/cache/nvdriver-firmware/$VERSION"

# Safety guard: never write to system directories.
case "$FW_DIR" in
    /Library/*|/System/*|/usr/*|/bin/*|/sbin/*)
        echo "error: refusing to write firmware into protected system path: $FW_DIR" >&2
        exit 1
        ;;
esac

sha256_file() {
    shasum -a 256 "$1" | awk '{print $1}'
}

file_size() {
    stat -f %z "$1"
}

verify_file() {
    local path="$1"
    local expected_sha="$2"
    local expected_size="$3"
    local label="$4"

    if [[ ! -f "$path" ]]; then
        echo "error: missing $label at $path" >&2
        return 1
    fi
    local actual_size
    actual_size="$(file_size "$path")"
    if [[ "$actual_size" != "$expected_size" ]]; then
        echo "error: $label size mismatch: got $actual_size bytes, expected $expected_size bytes" >&2
        return 1
    fi
    local actual_sha
    actual_sha="$(sha256_file "$path")"
    if [[ "$actual_sha" != "$expected_sha" ]]; then
        echo "error: $label SHA-256 mismatch:" >&2
        echo "  got:      $actual_sha" >&2
        echo "  expected: $expected_sha" >&2
        return 1
    fi
}

OUT_BIN="$FW_DIR/gsp_tu10x.bin"
VER_DIR="$FW_DIR/$VERSION"
VER_BIN="$VER_DIR/gsp_tu10x.bin"

if [[ "$FORCE" -eq 0 && -f "$OUT_BIN" ]]; then
    if verify_file "$OUT_BIN" "$TU10X_SHA256" "$TU10X_SIZE" "existing gsp_tu10x.bin" 2>/dev/null; then
        echo "==> $OUT_BIN already present and verified ($VERSION, $TU10X_SIZE bytes, sha256=$TU10X_SHA256)"
        exit 0
    fi
fi

mkdir -p "$FW_DIR" "$VER_DIR" "$CACHE_DIR"

BASE_URL="https://github.com/nvdriver/nvdriver-firmware/releases/download/linux-v${VERSION}"
ASSET="nvidia-linux-x86_64-${VERSION}-firmware.tar.zst"
MANIFEST_ASSET="nvidia-linux-x86_64-${VERSION}-firmware.json"

ARCHIVE_PATH="$CACHE_DIR/$ASSET"
ARCHIVE_SHA_PATH="$CACHE_DIR/$ASSET.sha256"
MANIFEST_PATH="$CACHE_DIR/$MANIFEST_ASSET"

download_if_needed() {
    local url="$1"
    local dest="$2"
    local expected_sha="${3:-}"
    local expected_size="${4:-}"

    if [[ "$FORCE" -eq 0 && -n "$expected_sha" && -f "$dest" ]]; then
        if verify_file "$dest" "$expected_sha" "$expected_size" "$(basename "$dest")" 2>/dev/null; then
            echo "==> Using cached $(basename "$dest")"
            return 0
        fi
    fi

    echo "==> Downloading $url"
    local tmp="${dest}.part.$$"
    rm -f "$tmp"
    curl --fail --location --retry 3 --output "$tmp" "$url"
    mv -f "$tmp" "$dest"
}

download_if_needed "$BASE_URL/$MANIFEST_ASSET" "$MANIFEST_PATH" "$MANIFEST_SHA256" "$MANIFEST_SIZE"
verify_file "$MANIFEST_PATH" "$MANIFEST_SHA256" "$MANIFEST_SIZE" "$MANIFEST_ASSET"

download_if_needed "$BASE_URL/$ASSET.sha256" "$ARCHIVE_SHA_PATH"
download_if_needed "$BASE_URL/$ASSET" "$ARCHIVE_PATH" "$ARCHIVE_SHA256" "$ARCHIVE_SIZE"
verify_file "$ARCHIVE_PATH" "$ARCHIVE_SHA256" "$ARCHIVE_SIZE" "$ASSET"

# Cross-check downloaded .sha256 sidecar against pinned archive hash.
SIDECAR_SHA="$(awk '{print $1}' "$ARCHIVE_SHA_PATH")"
if [[ "$SIDECAR_SHA" != "$ARCHIVE_SHA256" ]]; then
    echo "error: sidecar .sha256 ($SIDECAR_SHA) does not match pinned SHA-256 ($ARCHIVE_SHA256)" >&2
    exit 1
fi

# Cross-check manifest JSON record for files/firmware/gsp_tu10x.bin against pinned values.
(cd "$NVD_BUILD" && python3 - "$MANIFEST_PATH" "$VERSION" "$TU10X_SHA256" "$TU10X_SIZE") <<'PY'
import json, sys

manifest_path, version, expected_sha, expected_size = sys.argv[1], sys.argv[2], sys.argv[3], int(sys.argv[4])
with open(manifest_path, "r", encoding="utf-8") as f:
    doc = json.load(f)

if doc.get("schema") != 1 or doc.get("status") != "ready" or doc.get("version") != version:
    raise SystemExit(f"error: unexpected manifest header: schema={doc.get('schema')} status={doc.get('status')} version={doc.get('version')}")

matches = [r for r in doc.get("files", []) if r.get("path") == "files/firmware/gsp_tu10x.bin" and r.get("type") == "standalone"]
if len(matches) != 1:
    raise SystemExit(f"error: expected 1 gsp_tu10x.bin record in manifest, found {len(matches)}")

rec = matches[0]
if rec.get("sha256") != expected_sha or rec.get("size") != expected_size:
    raise SystemExit(f"error: manifest mismatch for gsp_tu10x.bin: {rec}")
PY

STAGE_DIR="$(mktemp -d "$NVD_BUILD/fw-stage.XXXXXXXX")"
trap 'rm -rf "$STAGE_DIR"' EXIT

extract_with_python_zstd() {
    local py_bin="$1"
    (cd "$NVD_BUILD" && "$py_bin" - "$ARCHIVE_PATH" "$STAGE_DIR") <<'PY'
import io, os, sys, tarfile, zstandard

archive_path, stage_dir = sys.argv[1], sys.argv[2]
dctx = zstandard.ZstdDecompressor()
wanted_prefixes = ("files/firmware/gsp_tu10x.bin", "manifest.json", "licenses/")

with open(archive_path, "rb") as fh:
    with dctx.stream_reader(fh) as reader:
        with tarfile.open(fileobj=reader, mode="r|") as tf:
            for member in tf:
                name = member.name.lstrip("./")
                if not (name == "files/firmware/gsp_tu10x.bin" or name == "manifest.json" or name.startswith("licenses/")):
                    continue
                if member.issym() or member.islnk() or ".." in name.split("/"):
                    raise SystemExit(f"error: unsafe tar entry: {member.name}")
                dest = os.path.join(stage_dir, name)
                if member.isdir():
                    os.makedirs(dest, exist_ok=True)
                elif member.isfile():
                    os.makedirs(os.path.dirname(dest), exist_ok=True)
                    src = tf.extractfile(member)
                    if src is None:
                        continue
                    with src, open(dest, "wb") as out:
                        while True:
                            chunk = src.read(1024 * 1024)
                            if not chunk:
                                break
                            out.write(chunk)
PY
}

echo "==> Extracting gsp_tu10x.bin from $ASSET"
if command -v zstd >/dev/null 2>&1; then
    zstd -dc "$ARCHIVE_PATH" | tar -xf - -C "$STAGE_DIR" \
        files/firmware/gsp_tu10x.bin manifest.json licenses
elif [[ -x "$NVD_BUILD/venv/bin/python3" ]] && "$NVD_BUILD/venv/bin/python3" -c 'import zstandard' 2>/dev/null; then
    extract_with_python_zstd "$NVD_BUILD/venv/bin/python3"
elif python3 -c 'import zstandard' 2>/dev/null; then
    extract_with_python_zstd python3
else
    # Bootstrap python-zstandard into $NVD_BUILD/venv without touching system Python or Homebrew.
    PY_SYS="${PYTHON3:-$(command -v "$HOME/.local/bin/python3.12" || command -v python3)}"
    if [[ ! -x "$NVD_BUILD/venv/bin/python3" ]]; then
        echo "==> Creating Python venv at $NVD_BUILD/venv for zstandard decompression"
        "$PY_SYS" -m venv "$NVD_BUILD/venv"
    fi
    echo "==> Installing zstandard package into $NVD_BUILD/venv"
    "$NVD_BUILD/venv/bin/pip" install --quiet zstandard
    extract_with_python_zstd "$NVD_BUILD/venv/bin/python3"
fi

STAGED_BIN="$STAGE_DIR/files/firmware/gsp_tu10x.bin"
verify_file "$STAGED_BIN" "$TU10X_SHA256" "$TU10X_SIZE" "extracted gsp_tu10x.bin"
verify_file "$STAGE_DIR/manifest.json" "$MANIFEST_SHA256" "$MANIFEST_SIZE" "extracted manifest.json"

# Atomic stage -> install inside $FW_DIR (never partial writes).
TMP_VER="$VER_DIR/.gsp_tu10x.bin.tmp.$$"
TMP_OUT="$FW_DIR/.gsp_tu10x.bin.tmp.$$"
cp "$STAGED_BIN" "$TMP_VER"
chmod 0644 "$TMP_VER"
mv -f "$TMP_VER" "$VER_BIN"

cp "$STAGE_DIR/manifest.json" "$VER_DIR/manifest.json"
if [[ -d "$STAGE_DIR/licenses" ]]; then
    rm -rf "$VER_DIR/licenses"
    cp -R "$STAGE_DIR/licenses" "$VER_DIR/licenses"
fi

cp "$VER_BIN" "$TMP_OUT"
chmod 0644 "$TMP_OUT"
mv -f "$TMP_OUT" "$OUT_BIN"

verify_file "$VER_BIN" "$TU10X_SHA256" "$TU10X_SIZE" "$VER_BIN"
verify_file "$OUT_BIN" "$TU10X_SHA256" "$TU10X_SIZE" "$OUT_BIN"

echo "==> Verified and installed:"
echo "  $OUT_BIN ($TU10X_SIZE bytes, sha256=$TU10X_SHA256)"
echo "  $VER_BIN"
