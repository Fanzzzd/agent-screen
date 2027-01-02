#!/usr/bin/env bash
# Checks that every file knope.toml versions holds the same version. knope
# refuses to prepare a release when two differ, and merging a release beside
# a change that adds a file leaves them apart with no conflict.
# Usage: check-versions.sh [repository root]
set -euo pipefail

cd "${1:-"$(dirname "$0")/../.."}"
versions="$(
  sed -n 's/^  "\(.*Cargo\.toml\)",$/\1/p' knope.toml | while IFS= read -r file; do
    printf '%s %s\n' "$(awk -F'"' '/^version = / { print $2; exit }' "$file")" "$file"
  done
  sed -n 's/^  { path = "Cargo\.lock", dependency = "\(.*\)" },$/\1/p' knope.toml | while IFS= read -r name; do
    printf '%s Cargo.lock %s\n' \
      "$(awk -F'"' -v name="$name" '/^name = / { found = $2 == name } found && /^version = / { print $2; exit }' Cargo.lock)" "$name"
  done
)"
echo "$versions"
if grep -Eqv '^[0-9]+\.[0-9]+\.[0-9]+ ' <<<"$versions" || [[ "$(cut -d' ' -f1 <<<"$versions" | sort -u | wc -l)" -ne 1 ]]; then
  echo "::error::The files knope.toml versions must all hold the version of apps/macos/Cargo.toml." >&2
  exit 1
fi
