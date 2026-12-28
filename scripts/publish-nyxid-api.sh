#!/bin/bash
# Publish both Rust client crates of one commit on dev as the branch nyxid-api.
# The branch holds nothing else, so a product that pins a commit of it
# downloads two small crates. It only ever moves forward.
# Usage: scripts/publish-nyxid-api.sh [<commit on dev>]
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
git fetch -q origin dev
source=$(git rev-parse --verify "${1:-origin/dev}^{commit}")
git merge-base --is-ancestor "$source" origin/dev || { echo "$source is not on dev" >&2; exit 1; }
previous=$(git ls-remote origin refs/heads/nyxid-api | cut -f1)
if [ -n "$previous" ]; then git fetch -q origin nyxid-api; fi

index=$(mktemp -d)
trap 'rm -rf "$index"' EXIT
export GIT_INDEX_FILE="$index/index"
for crate in nyxid-client nyxid-api; do
  git read-tree --prefix="crates/$crate/" "$source:crates/$crate"
done
git update-index --add --cacheinfo "100644,$(git rev-parse "$source:LICENSE"),LICENSE"
tree=$(git write-tree)
if [ -n "$previous" ] && [ "$(git rev-parse "$previous^{tree}")" = "$tree" ]; then
  echo "nyxid-api is current: $previous"
  exit
fi
version() { git show "$source:crates/$1/Cargo.toml" | sed -n 's/^version = "\(.*\)"/\1/p' | head -n 1; }
commit=$(printf 'nyxid-api %s with nyxid-client %s\n\nFrom %s on dev.\n' \
  "$(version nyxid-api)" "$(version nyxid-client)" "$source" |
  git commit-tree "$tree" ${previous:+-p "$previous"})
git push -q origin "$commit:refs/heads/nyxid-api"
echo "published $commit"
