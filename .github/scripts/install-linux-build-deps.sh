#!/usr/bin/env bash
set -euo pipefail

# DNS recovery is best effort; signed acquisition below remains mandatory.
bash "$(dirname "${BASH_SOURCE[0]}")/ensure-ubuntu-archive-dns.sh" || true
# Run the entire helper as root so its deadline can terminate apt descendants
# and its trap can remove the root/_apt-owned temporary index files.
sudo -n env DEBIAN_FRONTEND=noninteractive \
  bash "$(dirname "${BASH_SOURCE[0]}")/ubuntu-apt-acquire.sh" --host \
  libdbus-1-dev pkg-config ripgrep poppler-utils
