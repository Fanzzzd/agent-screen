#!/usr/bin/env bash
# Usage: check-packagers.sh <commit> [--existing-release]
set -euo pipefail

commit=${1:?missing commit}
linux=$(git ls-tree "$commit" -- apps/linux/scripts/package.sh)
windows=$(git ls-tree "$commit" -- apps/windows/scripts/package-beta.ps1)
macos_only=true
if [[ "$linux" == "100755 blob "* && -n "$windows" ]]; then
  script=$(git show "$commit:apps/windows/scripts/package-beta.ps1")
  if grep -Eiq '\[string\][[:space:]]*\$Version([[:space:],)=]|$)' <<< "$script"; then
    macos_only=false
  fi
fi

if [[ "${2:-}" == --existing-release ]]; then
  echo "macos_only=$macos_only"
elif [[ "$macos_only" == true ]]; then
  echo "::error::$commit lacks compatible Linux and Windows packagers. Wait for a nightly with executable package.sh and package-beta.ps1 -Version to soak, then rerun Prepare release." >&2
  exit 1
fi
