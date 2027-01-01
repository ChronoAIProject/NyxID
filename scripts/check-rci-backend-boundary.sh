#!/usr/bin/env bash
set -euo pipefail

if ! command -v rg >/dev/null 2>&1; then
  echo "backend boundary check requires ripgrep (rg); install it before checking" >&2
  exit 1
fi

require_no_matches() {
  local message=$1 status
  shift
  if "$@"; then
    echo "$message" >&2
    exit 1
  else
    status=$?
    if [ "$status" -ne 1 ]; then
      echo "$1 search failed with status $status" >&2
      exit "$status"
    fi
  fi
}

forbidden_source='nyxid[-_]crypto|x25519[-_]dalek|chacha20poly1305|XChaCha20Poly1305|hkdf::|\bHkdf\b|\bhkdf\s*='
require_no_matches "backend must not contain RCI crypto crate/import/direct dependency references" \
  rg --no-config -n "$forbidden_source" backend/Cargo.toml backend/src nyxid-core/Cargo.toml nyxid-core/src

tree="$(cargo tree -p nyxid --no-default-features --edges normal,build)"
require_no_matches "backend dependency graph contains RCI crypto packages" \
  grep -E 'nyxid-crypto|x25519-dalek|chacha20poly1305' <<<"$tree"

all_feature_tree="$(cargo tree -p nyxid --all-features --edges normal,build)"
require_no_matches "backend all-features graph contains nyxid-crypto" \
  grep -E 'nyxid-crypto' <<<"$all_feature_tree"
