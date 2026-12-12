#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
#
# Unified offline verification harness for nvdriver-macos.
# Runs all host unit tests, kext static builds/verifications, firmware checks,
# userspace RMAPI/CLI checks, AIR->NIR->NAK->SM75 shader pipeline tests, and
# sandboxed NVDMetal.bundle verification.
#
# Hardware safety: NEVER uses sudo, NEVER loads/installs kexts or bundles,
# and NEVER opens or touches the live GPU.

set -euo pipefail

export PATH="$HOME/.cargo/bin:$PATH"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
NVD_BUILD="${NVD_BUILD:-$HOME/nvd-build}"
LOG_DIR="$NVD_BUILD/verify-logs"
FIRMWARE="$NVD_BUILD/firmware/gsp_tu10x.bin"
SANDBOX_PROFILE='(version 1) (allow default) (deny iokit-open)'

QUICK=false
VERBOSE=false

usage() {
    cat <<'EOF'
Usage: bash tools/verify-all.sh [options]

Options:
  --quick     Skip the ~1,879 upstream core/ (nv-core) unit tests
  --verbose   Stream full command output instead of capturing per-step logs
  -h, --help  Show this help message

Environment:
  NVD_BUILD   APFS build directory (default: $HOME/nvd-build)
EOF
}

for arg in "$@"; do
    case "$arg" in
        --quick) QUICK=true ;;
        --verbose) VERBOSE=true ;;
        -h|--help) usage; exit 0 ;;
        *)
            echo "error: unknown argument: $arg" >&2
            usage >&2
            exit 2
            ;;
    esac
done

mkdir -p "$LOG_DIR"

# Parallel arrays for summary table (compatible with macOS bash 3.2)
CHECK_NAMES=()
CHECK_STATUS=()
CHECK_TIME=()
CHECK_NOTES=()

PASS_COUNT=0
FAIL_COUNT=0
SKIP_COUNT=0

record_result() {
    local name="$1"
    local status="$2"
    local elapsed="$3"
    local note="$4"

    CHECK_NAMES+=("$name")
    CHECK_STATUS+=("$status")
    CHECK_TIME+=("${elapsed}s")
    CHECK_NOTES+=("$note")

    case "$status" in
        PASS) PASS_COUNT=$((PASS_COUNT + 1)) ;;
        FAIL) FAIL_COUNT=$((FAIL_COUNT + 1)) ;;
        SKIP) SKIP_COUNT=$((SKIP_COUNT + 1)) ;;
    esac
}

run_check() {
    local name="$1"
    local log_slug="$2"
    shift 2

    local log_file="$LOG_DIR/${log_slug}.log"
    local start_ts end_ts elapsed rc
    start_ts="$(date +%s)"

    echo "==> [$name]"
    set +e
    if $VERBOSE; then
        "$@" 2>&1 | tee "$log_file"
        rc="${PIPESTATUS[0]}"
    else
        "$@" >"$log_file" 2>&1
        rc=$?
    fi
    set -e

    end_ts="$(date +%s)"
    elapsed=$((end_ts - start_ts))

    if [[ $rc -eq 0 ]]; then
        echo "    PASS (${elapsed}s)"
        record_result "$name" "PASS" "$elapsed" ""
    else
        echo "    FAIL (exit $rc, ${elapsed}s) -- see $log_file"
        if ! $VERBOSE; then
            echo "    --- last 20 lines of $log_file ---"
            tail -n 20 "$log_file" | sed 's/^/    | /'
        fi
        record_result "$name" "FAIL" "$elapsed" "exit $rc ($log_file)"
    fi
}

check_core_tests() {
    CARGO_TARGET_DIR="$NVD_BUILD/core" \
        cargo test --manifest-path "$REPO_ROOT/core/Cargo.toml"
}

check_nv_xnu_tests() {
    CARGO_TARGET_DIR="$NVD_BUILD/nv-xnu-host" \
        cargo test --manifest-path "$REPO_ROOT/kernel/nv-xnu/Cargo.toml"
}

check_rmapi_and_smi() {
    echo "--- userspace/rmapi cargo test ---"
    CARGO_TARGET_DIR="$NVD_BUILD/rmapi" \
        cargo test --manifest-path "$REPO_ROOT/userspace/rmapi/Cargo.toml" || return $?

    echo "--- userspace/tools/nvd-smi cargo test ---"
    CARGO_TARGET_DIR="$NVD_BUILD/nvd-smi" \
        cargo test --manifest-path "$REPO_ROOT/userspace/tools/nvd-smi/Cargo.toml" || return $?

    echo "--- nvd-smi --mock --json ---"
    local json_out
    json_out="$(CARGO_TARGET_DIR="$NVD_BUILD/nvd-smi" \
        cargo run --quiet --manifest-path "$REPO_ROOT/userspace/tools/nvd-smi/Cargo.toml" \
        -- --mock --json)" || return $?
    printf '%s\n' "$json_out"
    printf '%s\n' "$json_out" | python3 -m json.tool >/dev/null
}

check_fwcheck() {
    CARGO_TARGET_DIR="$NVD_BUILD/nvd-fwcheck" \
        cargo run --release --quiet \
        --manifest-path "$REPO_ROOT/userspace/tools/nvd-fwcheck/Cargo.toml" \
        -- "$FIRMWARE"
}

check_metal_and_sandbox() {
    local bin="$NVD_BUILD/NVDMetal.bundle/Contents/MacOS/NVDMetal"
    local surface_profile="$SANDBOX_PROFILE"' (allow iokit-open (iokit-registry-entry-class "IOSurfaceRootUserClient"))'

    echo "--- tools/build-metal.sh ---"
    bash "$REPO_ROOT/tools/build-metal.sh" || return $?

    echo "--- codesign --verify --deep --strict ---"
    codesign --verify --deep --strict --verbose=2 "$NVD_BUILD/NVDMetal.bundle" || return $?

    echo "--- sandboxed (deny iokit-open) nvd-metal-test ---"
    sandbox-exec -p "$SANDBOX_PROFILE" "$NVD_BUILD/nvd-metal-test" "$bin" || return $?
    sandbox-exec -p "$SANDBOX_PROFILE" "$NVD_BUILD/nvd-metal-compute" --offline "$bin" || return $?
    sandbox-exec -p "$SANDBOX_PROFILE" "$NVD_BUILD/nvd-metal-graphics-compiler" "$bin" || return $?
    sandbox-exec -p "$SANDBOX_PROFILE" "$NVD_BUILD/nvd-metal-triangle" --offline "$bin" || return $?

    echo "--- offline IOSurface composition (only IOSurfaceRootUserClient allowed) ---"
    sandbox-exec -p "$surface_profile" "$NVD_BUILD/nvd-metal-render" --offline-iosurface "$bin"
}

echo "nvdriver-macos offline verification harness"
echo "  REPO_ROOT : $REPO_ROOT"
echo "  NVD_BUILD : $NVD_BUILD"
echo "  LOG_DIR   : $LOG_DIR"
echo "  QUICK     : $QUICK"
echo ""

# 1. core/ unit tests
if $QUICK; then
    echo "==> [core/ unit tests]"
    echo "    SKIP (--quick)"
    record_result "core/ unit tests" "SKIP" "0" "skipped via --quick"
else
    run_check "core/ unit tests" "01-core-tests" check_core_tests
fi

# 2. kernel/nv-xnu host unit tests
run_check "kernel/nv-xnu host tests" "02-nv-xnu-host" check_nv_xnu_tests

run_check "kernel/nv-display host tests" "02-nv-display" \
    env CARGO_TARGET_DIR="$NVD_BUILD/nv-display-host" cargo test --manifest-path "$REPO_ROOT/kernel/nv-display/Cargo.toml"
run_check "userspace/air host tests" "02-air-host" \
    env CARGO_TARGET_DIR="$NVD_BUILD/air-host" cargo test --manifest-path "$REPO_ROOT/userspace/air/Cargo.toml"

run_check "IOAccel2 resource, map and display" "02-ioaccel2-host" \
    bash "$REPO_ROOT/tools/test-accel2.sh"

# 3. NVDCore.kext build + static verification
run_check "NVDCore.kext (--verify)" "03-nvdcore-kext" \
    bash "$REPO_ROOT/tools/build-kext.sh" --verify

# 4. NVDFramebuffer.kext build + static verification
run_check "NVDFramebuffer.kext (--verify)" "04-nvdframebuffer-kext" \
    bash "$REPO_ROOT/tools/build-fb-kext.sh" --verify

# 5. NVDAccel.kext build + static verification
run_check "NVDAccel.kext (--verify)" "05-nvdaccel-kext" \
    bash "$REPO_ROOT/tools/build-accel-kext.sh" --verify

if [[ "$(sw_vers -buildVersion)" == 25G342 ]]; then
    run_check "NVDAccel2.kext (--verify)" "05-nvdaccel2-kext" \
        bash "$REPO_ROOT/tools/build-accel2-kext.sh" --verify
else
    record_result "NVDAccel2.kext (--verify)" "SKIP" "0" "requires build 25G342"
fi

# 6. userspace/rmapi + nvd-smi tests + --mock --json
run_check "rmapi + nvd-smi (--mock --json)" "06-rmapi-nvd-smi" check_rmapi_and_smi

# 7. nvd-fwcheck against gsp_tu10x.bin
if [[ -f "$FIRMWARE" ]]; then
    run_check "nvd-fwcheck (gsp_tu10x.bin)" "07-nvd-fwcheck" check_fwcheck
else
    echo "==> [nvd-fwcheck (gsp_tu10x.bin)]"
    echo "    SKIP: $FIRMWARE not found."
    echo "    Hint: run 'bash tools/fetch-firmware.sh' to download & verify TU106 GSP-RM firmware."
    record_result "nvd-fwcheck (gsp_tu10x.bin)" "SKIP" "0" "missing firmware; run tools/fetch-firmware.sh"
fi

# 8. NVDMetal.bundle build + codesign + sandboxed nvd-metal-test
#    (Run before test-air-pipeline.sh so NVDMetal.bundle is guaranteed up to date.)
run_check "NVDMetal.bundle + codesign + sandbox test" "08-nvd-metal" check_metal_and_sandbox

# 9. AIR -> NIR -> NAK -> SM 75 SASS pipeline
run_check "AIR->NIR->NAK->SM75 pipeline" "09-air-pipeline" \
    bash "$REPO_ROOT/tools/test-air-pipeline.sh"

# Summary table
echo ""
echo "================================================================================"
printf "%-42s %-8s %-8s %s\n" "CHECK" "STATUS" "TIME" "NOTES"
echo "--------------------------------------------------------------------------------"
i=0
while [[ $i -lt ${#CHECK_NAMES[@]} ]]; do
    printf "%-42s %-8s %-8s %s\n" \
        "${CHECK_NAMES[$i]}" \
        "${CHECK_STATUS[$i]}" \
        "${CHECK_TIME[$i]}" \
        "${CHECK_NOTES[$i]}"
    i=$((i + 1))
done
echo "================================================================================"
echo "Summary: PASS=$PASS_COUNT  FAIL=$FAIL_COUNT  SKIP=$SKIP_COUNT"
echo "Logs:    $LOG_DIR"

if [[ $FAIL_COUNT -ne 0 ]]; then
    exit 1
fi
exit 0
