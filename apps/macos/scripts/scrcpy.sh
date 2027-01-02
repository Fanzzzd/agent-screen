#!/usr/bin/env bash
# Fetch scrcpy-server, the on-device half of scrcpy that streams an Android
# phone's screen as H.264 and takes its input, into target/, checked against
# a pinned hash. Prints the path of the server file.
#
# Usage: scripts/scrcpy.sh
set -euo pipefail

# SERVER_VERSION in crates/model/src/scrcpy/mod.rs names the same version; a
# test there fails when they differ.
version=5.2
sha256=24c077cb675b72adfa759e9d46a561585201a999fba172e196de85c71aae7e56

cd "$(dirname "$0")/.."
dir="$(cd ../.. && pwd)/target/scrcpy-v$version"
file="$dir/scrcpy-server"

need_download=1
if [[ -f "$file" ]]; then
  existing_sha="$(shasum -a 256 "$file" | cut -d' ' -f1)"
  if [[ "$existing_sha" == "$sha256" ]]; then
    need_download=0
  else
    echo "warning: cached $file sha256 is $existing_sha, expected $sha256; re-downloading" >&2
  fi
fi

if [[ "$need_download" == 1 ]]; then
  tmp="$(mktemp -d)"
  stage=""
  trap 'rm -rf "$tmp" ${stage:+"$stage"}' EXIT
  download="$tmp/scrcpy-server-v$version"
  curl --retry 2 -fsSL -o "$download" "https://github.com/Genymobile/scrcpy/releases/download/v$version/scrcpy-server-v$version"
  got="$(shasum -a 256 "$download" | cut -d' ' -f1)"
  if [[ "$got" != "$sha256" ]]; then
    echo "error: scrcpy-server-v$version is $got, expected $sha256" >&2
    exit 1
  fi
  mkdir -p "$dir"
  stage="$(mktemp "$dir/.scrcpy-server.XXXXXX")"
  cp "$download" "$stage"
  mv -f "$stage" "$file"
  stage=""
fi

if [[ ! -f "$file" || ! -s "$file" ]]; then
  echo "error: scrcpy-server at $file is missing or empty" >&2
  exit 1
fi
echo "$file"
