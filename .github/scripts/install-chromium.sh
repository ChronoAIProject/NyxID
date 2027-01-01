#!/usr/bin/env bash
set -uo pipefail
tool="$1"

# The browser itself. Without it there is nothing to test.
installed=false
for attempt in 1 2 3; do
  if timeout --kill-after=10 150 npx --no-install "$tool" install chromium; then
    installed=true
    break
  fi
  echo "::warning::Chromium did not arrive on attempt $attempt."
done
[[ "$installed" == true ]] || exit 1

# Its system packages. The runner image already has the libraries, so these
# are mostly fonts. A slow package server must not end the job: a browser
# that cannot start fails the tests of the next step.
for attempt in 1 2; do
  if timeout --kill-after=10 150 npx --no-install "$tool" install-deps chromium; then
    exit 0
  fi
  echo "::warning::The system packages of Chromium did not arrive on attempt $attempt."
  # The package manager outlives its caller and goes on. Wait on its POSIX
  # locks without deleting lock files or interrupting the process that owns
  # them, so that the next attempt finds what it installed.
  sudo -n timeout --kill-after=5 60 /usr/bin/python3 -I - <<'PY' || echo "::warning::The package manager is still busy."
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
echo "::warning::Going on without the remaining system packages of Chromium."
