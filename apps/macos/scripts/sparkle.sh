#!/usr/bin/env bash
# Fetch Sparkle, the update framework release builds embed (ADR 0012), into
# target/, checked against a pinned hash. Prints the folder holding
# Sparkle.framework and bin/ (sign_update, generate_appcast).
#
# Usage: scripts/sparkle.sh
set -euo pipefail

version=2.11.2
sha256=5bf1bedbee125ed4de7fa2499969976ba5bd8e2a5bd0c2e3a6ad8757178ac528

cd "$(dirname "$0")/.."
dir="$(cd ../.. && pwd)/target/sparkle-$version"
# rust-cache empties folders in target/ it doesn't know but keeps them, so
# only a file shows that the copy is whole.
stamp="$dir/.stamp"
if [[ ! -f "$stamp" || "$(<"$stamp")" != "$sha256" ]]; then
  archive="$(mktemp -d)/Sparkle-$version.tar.xz"
  curl -fsSL -o "$archive" "https://github.com/sparkle-project/Sparkle/releases/download/$version/Sparkle-$version.tar.xz"
  got="$(shasum -a 256 "$archive" | cut -d' ' -f1)"
  if [[ "$got" != "$sha256" ]]; then
    echo "error: Sparkle-$version.tar.xz is $got, expected $sha256" >&2
    exit 1
  fi
  rm -rf "$dir"
  mkdir -p "$dir"
  tar -xf "$archive" -C "$dir"
  printf '%s\n' "$sha256" >"$stamp"
  rm -f "$archive"
fi
echo "$dir"
