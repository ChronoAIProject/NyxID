#!/usr/bin/env bash
set -euo pipefail

for attempt in 1 2 3; do
  if timeout --kill-after=10 150 npx --no-install "$1" install --with-deps chromium; then
    exit 0
  else
    status=$?
  fi
  if (( attempt == 3 )); then
    exit "$status"
  fi
  echo "::warning::Chromium installation failed on attempt $attempt. Waiting before retry."
  # A package manager may outlive its caller. Wait on its POSIX locks
  # without deleting lock files or interrupting the process that owns them.
  sudo -n timeout --kill-after=5 40 /usr/bin/python3 -I - <<'PY'
import fcntl

for path in ("/var/lib/apt/lists/lock", "/var/cache/apt/archives/lock",
             "/var/lib/dpkg/lock-frontend", "/var/lib/dpkg/lock"):
    try:
        with open(path, "r+b") as lock:
            fcntl.lockf(lock, fcntl.LOCK_EX)
    except FileNotFoundError:
        pass
PY
done
