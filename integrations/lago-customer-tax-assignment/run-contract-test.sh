#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
set -euo pipefail
exec python3 "$(dirname "$0")/run_contract_test.py" "$@"
