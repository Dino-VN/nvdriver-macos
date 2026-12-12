#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# File-only deployment. See package/README.md for backup and AuxKC limits.
set -euo pipefail
exec python3 -I -B "$(dirname "${BASH_SOURCE[0]}")/deploy.py" install "$@"
