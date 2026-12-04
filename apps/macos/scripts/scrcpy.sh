#!/usr/bin/env bash
# Fetch scrcpy-server, the on-device half of scrcpy that streams an Android
# phone's screen as H.264 and takes its input, into target/, checked against
# a pinned hash. Prints the path of the server file.
#
# Usage: scripts/scrcpy.sh
set -euo pipefail

version=5.0.1
sha256=764eb6f79811d5211fe9df341120882ba9994c7a61b897d7bf3fb662e53bc536

cd "$(dirname "$0")/.."
dir="$(cd ../.. && pwd)/target/scrcpy-v$version"
file="$dir/scrcpy-server"
if [[ ! -f "$file" ]] || [[ "$(shasum -a 256 "$file" | cut -d' ' -f1)" != "$sha256" ]]; then
  download="$(mktemp -d)/scrcpy-server-v$version"
  curl -fsSL -o "$download" "https://github.com/Genymobile/scrcpy/releases/download/v$version/scrcpy-server-v$version"
  got="$(shasum -a 256 "$download" | cut -d' ' -f1)"
  if [[ "$got" != "$sha256" ]]; then
    echo "error: scrcpy-server-v$version is $got, expected $sha256" >&2
    exit 1
  fi
  mkdir -p "$dir"
  mv "$download" "$file"
fi
echo "$file"
