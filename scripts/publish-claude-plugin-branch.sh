#!/usr/bin/env bash
# Publish integrations/claude-plugin as the root of the `claude-plugin` branch.
#
# The Claude directory counts every file of the branch it follows and stops at
# 10,000 files and folders, so it follows this branch and not `main`.
# Adds one commit when the folder changed, never rewrites the branch.
set -euo pipefail

remote=${1:-origin}
branch=claude-plugin
tree=$(git rev-parse HEAD:integrations/claude-plugin)
version=$(git show HEAD:integrations/claude-plugin/.claude-plugin/plugin.json |
  python3 -c 'import json, sys; print(json.load(sys.stdin)["version"])')

parent=()
if [ -n "$(git ls-remote --heads "$remote" "refs/heads/$branch")" ]; then
  git fetch --quiet --depth 1 "$remote" "refs/heads/$branch"
  tip=$(git rev-parse FETCH_HEAD)
  if [ "$(git rev-parse "$tip^{tree}")" = "$tree" ]; then
    echo "$branch already has version $version"
    exit 0
  fi
  parent=(-p "$tip")
fi

commit=$(git commit-tree "$tree" ${parent[@]+"${parent[@]}"} \
  -m "Claude plugin $version" -m "Built from $(git rev-parse HEAD)")
git push --quiet "$remote" "$commit:refs/heads/$branch"
echo "$branch is now version $version ($commit)"
