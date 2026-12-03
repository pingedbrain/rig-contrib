#!/usr/bin/env bash
# Prepares the release PR content for X.Y.Z in the working tree. It does not commit,
# push, tag or publish. See CONTRIBUTING.md (Releases).
#
# Usage: ci/release.sh X.Y.Z   (from anywhere; the tree must be clean)
#
# It bumps [workspace.package] version and the nine internal [workspace.dependencies]
# versions, turns each CHANGELOG's "## Unreleased" into "## X.Y.Z (date)" (a crate with
# no entries gets the no-changes line), runs `cargo update -w --offline`, and runs
# ci/check-versions.sh. Running it again on its own output is refused, because the
# version is no longer greater than the current one.
set -euo pipefail

usage() { echo "usage: ci/release.sh X.Y.Z" >&2; exit 2; }
die() { echo "release.sh: $*" >&2; exit 1; }

[ $# -eq 1 ] || usage
new=$1
[[ $new =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "version must look like X.Y.Z, got '$new'"

cd "$(dirname "$0")/.."

[ -z "$(git status --porcelain)" ] || die "working tree is dirty; commit or stash first"

cur=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
[ -n "$cur" ] || die "no [workspace.package] version found in Cargo.toml"
[ "$cur" != "$new" ] || die "version $new is already the current version"
top=$(printf '%s\n%s\n' "$cur" "$new" | sort -V | tail -n 1)
[ "$top" = "$new" ] || die "$new is not greater than the current version $cur"

date_utc=$(date -u +%F)
nochg="- No changes; released with the other crates."

# Published crates are the members whose manifest does not say publish = false.
published=()
for manifest in crates/*/Cargo.toml; do
  if ! grep -q '^publish = false' "$manifest"; then
    published+=("$(dirname "$manifest")")
  fi
done
[ "${#published[@]}" -eq 9 ] || die "expected 9 published crates, found ${#published[@]}"

for dir in "${published[@]}"; do
  changelog="$dir/CHANGELOG.md"
  [ -f "$changelog" ] || die "$changelog is missing"
  if grep -q "^## $new " "$changelog"; then
    die "$changelog already has a $new section"
  fi
  tmp=$(mktemp)
  awk -v v="$new" -v d="$date_utc" -v nochg="$nochg" '
    { L[NR] = $0 }
    END {
      n = NR; u = 0
      for (i = 1; i <= n; i++) if (L[i] == "## Unreleased") { u = i; break }
      if (u) {
        j = u + 1; has = 0
        while (j <= n && L[j] !~ /^## /) { if (L[j] ~ /[^[:space:]]/) has = 1; j++ }
        for (i = 1; i < u; i++) print L[i]
        print "## " v " (" d ")"
        if (has) { for (i = u + 1; i < j; i++) print L[i] }
        else { print ""; print nochg; print "" }
        for (i = j; i <= n; i++) print L[i]
      } else {
        anchor = n + 1
        for (i = 1; i <= n; i++) if (L[i] ~ /^## /) { anchor = i; break }
        for (i = 1; i < anchor; i++) print L[i]
        print "## " v " (" d ")"; print ""; print nochg; print ""
        for (i = anchor; i <= n; i++) print L[i]
      }
    }' "$changelog" > "$tmp"
  mv "$tmp" "$changelog"
done

# Workspace version: only the first, [workspace.package], line is exact.
sed -i "0,/^version = \"$cur\"\$/s//version = \"$new\"/" Cargo.toml
# Internal crates: path dependencies in [workspace.dependencies].
sed -i -E "/^rig-[a-z-]+ = \{ path = \"crates\//s/version = \"$cur\"/version = \"$new\"/" Cargo.toml

cargo update -w --offline

ci/check-versions.sh

echo
echo "release $new prepared (from $cur) in $(pwd)"
echo "changed files:"
git status --short
echo
git diff --stat
echo
echo "CHANGELOG headings now at $new:"
grep -l "^## $new (" crates/*/CHANGELOG.md | sed 's/^/  /'
echo
echo "Nothing is committed. Review the diff, then commit as chore: release $new."
