#!/usr/bin/env bash
# Read asset names on stdin. Only previous nightly runs' packages expire.
set -euo pipefail
run=${1:?missing nightly run number}
[[ "$run" =~ ^[1-9][0-9]*$ ]] || exit 2
pattern='^AgentScreen-[0-9]+\.[0-9]+\.[0-9]+-nightly\.[0-9]{8}\.([1-9][0-9]*)(\.dmg|-windows-x86_64-preview\.zip|-linux-x86_64\.(tar\.gz|deb))(\.sha256)?$'
while IFS= read -r asset; do
  if [[ "$asset" =~ $pattern ]] && ((BASH_REMATCH[1] < run)); then
    echo "$asset"
  fi
done
