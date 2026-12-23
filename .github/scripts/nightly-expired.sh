#!/usr/bin/env bash
# Read asset names on stdin and print the packages this nightly replaces: those of
# earlier runs, and those an earlier attempt of the same run published on another day.
set -euo pipefail
version=${1:?missing nightly version}
number='[0-9]+\.[0-9]+\.[0-9]+-nightly\.[0-9]{8}\.([1-9][0-9]*)'
[[ "$version" =~ ^$number$ ]] || exit 2
run=${BASH_REMATCH[1]}
pattern="^AgentScreen-($number)(\\.dmg|-windows-x86_64-preview\\.zip|-linux-x86_64\\.(tar\\.gz|deb))(\\.sha256)?\$"
while IFS= read -r asset; do
  if [[ "$asset" =~ $pattern ]] && [[ "${BASH_REMATCH[1]}" != "$version" ]] && ((BASH_REMATCH[2] <= run)); then
    echo "$asset"
  fi
done
