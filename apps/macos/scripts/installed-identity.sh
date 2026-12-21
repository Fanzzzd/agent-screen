#!/usr/bin/env bash
# Print the valid signing identity matching the installed bundle's leaf.
# Renewed certificates can share the same Authority name.
set -euo pipefail

installed="${1:?installed app path}"
certs="$(mktemp -d)"
trap 'rm -rf "$certs"' EXIT
codesign -dvv --extract-certificates="$certs/cert" "$installed" 2>/dev/null
[[ -f "$certs/cert0" ]]
leaf="$(shasum -a 1 < "$certs/cert0")"
security find-identity -v -p codesigning |
  awk -v hash="${leaf%% *}" '!found && tolower($2) == hash { print $2; found = 1 } END { exit !found }'
