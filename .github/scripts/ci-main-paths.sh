#!/usr/bin/env bash
# Whether a push to main needs the macOS and Windows jobs. It compares with
# the newest commit of main CI passed on, not with the push before: that one
# may have failed, or been cancelled for this one (cancel-superseded.sh),
# and its changes are still unchecked. Prints ci-paths.sh's answer, or
# macos=true when no such commit is found.
#
# Usage: ci-main-paths.sh <head sha>, in a clone with main's history
# Env: GH_TOKEN, GITHUB_REPOSITORY
set -euo pipefail

head="$1"
here="$(cd "$(dirname "$0")" && pwd)"
green="$(gh api --method GET "repos/${GITHUB_REPOSITORY:?}/actions/workflows/ci.yml/runs" \
  -f branch=main -f event=push -f status=success -f per_page=30 --jq '.workflow_runs[].head_sha')"
for sha in $green; do
  if git merge-base --is-ancestor "$sha" "$head" 2>/dev/null; then
    echo "Comparing with $sha, the newest commit of main CI passed on." >&2
    exec "$here/ci-paths.sh" "$sha" "$head"
  fi
done
echo "CI passed on no recent commit of main: run the macOS build." >&2
echo macos=true
