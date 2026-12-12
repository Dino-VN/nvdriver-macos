#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# File-only removal or rollback. Never changes a kernel collection.
set -euo pipefail
exec python3 -I -B "$(dirname "${BASH_SOURCE[0]}")/deploy.py" uninstall "$@"
