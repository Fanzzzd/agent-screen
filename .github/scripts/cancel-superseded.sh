#!/usr/bin/env bash
# Cancels CI's older push runs on main whose macOS job still waits for a
# runner: the newer push holds their changes, and its run tests them. A run
# whose macOS job started, ended, was skipped or isn't there yet is left
# alone, so no Mac's work is thrown away.
#
# Nothing needs the cancelled run: a nightly builds only main's head, a
# release builds a nightly's commit, and ci-main-paths.sh compares with the
# newest commit CI passed on. rerun-unassigned.sh leaves such a run alone.
#
# Usage: cancel-superseded.sh <this run's id>
# Env: GH_TOKEN, GITHUB_REPOSITORY; DRY_RUN=1 cancels nothing
set -euo pipefail

self="$1"
repo="${GITHUB_REPOSITORY:?}"
mac='macOS build and tests'

runs="$(gh api --method GET "repos/$repo/actions/workflows/ci.yml/runs" \
  -f branch=main -f event=push -f per_page=30 \
  --jq '.workflow_runs[] | select(.status != "completed") | .id')"
for run in $runs; do
  # Run ids grow, so a larger one is a newer push.
  ((run < self)) || continue
  state="$(gh api "repos/$repo/actions/runs/$run/jobs?per_page=100" \
    --jq ".jobs[] | select(.name == \"$mac\") | if .status == \"queued\" and (.runner_id // 0) == 0 then \"waiting\" else .status end")"
  if [[ "$state" != waiting ]]; then
    echo "Run $run: its macOS job is ${state:-not there yet}; leaving it."
    continue
  fi
  echo "Run $run: no Mac took it yet, and run $self tests its changes; cancelling."
  [[ "${DRY_RUN:-0}" == 1 ]] && continue
  # It may have ended since; that is no failure of this push.
  gh api -X POST "repos/$repo/actions/runs/$run/cancel" >/dev/null || echo "::warning::could not cancel run $run"
done
