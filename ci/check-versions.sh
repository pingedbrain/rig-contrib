#!/usr/bin/env bash
# Fails when an internal crate's version in [workspace.dependencies] is not the
# [workspace.package] version. The release PR bumps both (see CONTRIBUTING.md).
# Usage: ci/check-versions.sh   (from anywhere)
set -euo pipefail

cd "$(dirname "$0")/.."

pkg=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml)
[ -n "$pkg" ] || { echo "no [workspace.package] version found" >&2; exit 1; }

status=0
while IFS= read -r line; do
  name=${line%% *}
  dep=$(printf '%s\n' "$line" | sed -n 's/.*version = "\([^"]*\)".*/\1/p')
  if [ "$dep" != "$pkg" ]; then
    echo "FAIL: [workspace.dependencies] $name is $dep, [workspace.package] is $pkg" >&2
    status=1
  fi
done < <(grep -E '^rig-[a-z-]+ = \{ path = "crates/' Cargo.toml)

[ "$status" -eq 0 ] && echo "ok: internal dependency versions match $pkg"
exit "$status"
