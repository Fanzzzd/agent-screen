#!/usr/bin/env bash
# Reruns a finished workflow run when every job that failed or was
# cancelled did so because GitHub found no runner for it, which GitHub
# says in the job's annotation. A test that failed, a step that failed and
# a run cancelled by a newer push are left alone, and so is a pull
# request's run once the pull request has a newer one: its rerun would
# join the pull request's concurrency group and cancel the newer run. For
# the same reason, a run cancelled before any job started stays cancelled.
# CI's run on main is left alone once main has a newer one, which tests the
# same changes and more (ci-main-paths.sh).
#
# A rerun starts only once the attempt before it ended, so a run never
# holds two Macs.
#
# A rerun started with GITHUB_TOKEN fires workflow_run again when it
# finishes (canonical/snapd's bot attempts 2 to 5 of Tests run
# 44635926113, 19 to 20 November, each followed a workflow_run of the
# attempt before), so MAX_ATTEMPTS is what bounds the reruns.
#
# Usage: rerun-unassigned.sh <run id> | --scheduled
# Env: GH_TOKEN, GITHUB_REPOSITORY; MAX_ATTEMPTS (default 6 for CI, 3 for
# the rest, which build for much longer once a Mac takes them);
# DRY_RUN=1 prints the verdict without rerunning; ATTEMPT picks an older
# attempt, with DRY_RUN, to check the verdict on past runs.
set -euo pipefail

run="$1"
repo="${GITHUB_REPOSITORY:?}"
unassigned='was not acquired by Runner'
# CI's summary job fails whenever another job failed. Without a runner
# annotation of its own it says nothing about why, and a rerun of the
# failed jobs reruns it too.
summary='CI passed'

if [[ "$run" == --scheduled ]]; then
  # CI's last retry, and any the completed event missed. Not Release: a
  # delayed one could overwrite a newer Homebrew cask.
  since="$(jq -nr 'now - 86400 | todate')"
  ids="$(gh api --paginate --method GET "repos/$repo/actions/workflows/ci.yml/runs" \
    -f created=">=$since" -f per_page=100 |
    jq -r '.workflow_runs[] | select(.run_attempt < 6 and .status == "completed"
      and (.conclusion == "failure" or .conclusion == "cancelled")
      and (.updated_at | fromdate) <= (now - 1200)) | "\(.id):\(.run_attempt)"')"
  failed=0
  for found in $ids; do
    # Re-read the run before acting. It may have been retried manually.
    EXPECT_ATTEMPT="${found#*:}" "$0" "${found%%:*}" || failed=1
  done
  exit "$failed"
fi

IFS=$'\t' read -r latest_attempt event head_branch workflow_id workflow_name status conclusion < <(
  gh api "repos/$repo/actions/runs/$run" --jq '[.run_attempt, .event, .head_branch, .workflow_id, .name, .status, .conclusion] | @tsv')
attempt="$latest_attempt"
max="${MAX_ATTEMPTS:-$([[ "$workflow_name" == CI ]] && echo 6 || echo 3)}"
if [[ "${DRY_RUN:-0}" == 1 && -n "${ATTEMPT:-}" ]]; then
  attempt="$ATTEMPT"
elif [[ "$latest_attempt" != "${EXPECT_ATTEMPT:-1}" || "$status" != completed ||
      ( "$conclusion" != failure && "$conclusion" != cancelled ) ]]; then
  echo "Run $run is no longer eligible for this retry."
  exit 0
fi
jobs="$(gh api --paginate "repos/$repo/actions/runs/$run/attempts/$attempt/jobs?per_page=100" \
  --jq '.jobs[] | select(.conclusion == "failure" or .conclusion == "cancelled" or .conclusion == "timed_out") | "\(.id)\t\(.name)"')"

if [[ -z "$jobs" ]]; then
  # A run cancelled while it waited for its concurrency group has no jobs.
  # A newer run took its place, or someone cancelled it. A rerun would wait
  # in the group again and cancel whichever run waits there now.
  if [[ "$conclusion" == cancelled &&
        "$(gh api "repos/$repo/actions/runs/$run/attempts/$attempt/jobs?per_page=1" --jq .total_count)" == 0 ]]; then
    echo "Run $run attempt $attempt: cancelled before any job started; not rerunning, which could cancel a newer waiting run."
    exit 0
  fi
  echo "Run $run attempt $attempt: no failed or cancelled job."
  exit 0
fi

stuck=0
other=0
while IFS=$'\t' read -r id name; do
  messages="$(gh api "repos/$repo/check-runs/$id/annotations" --jq '[.[] | select(.annotation_level == "failure") | .message] | join(" / ")')"
  if [[ "$messages" == *"$unassigned"* ]]; then
    echo "no runner: $name"
    stuck=$((stuck + 1))
  elif [[ "$name" == "$summary" ]]; then
    # It failed because another job did; that job decides.
    echo "summary: $name"
  else
    echo "other: $name: ${messages:-no annotation}"
    other=$((other + 1))
  fi
done <<<"$jobs"

if ((stuck == 0 && other == 0)); then
  echo "Run $run attempt $attempt: only the summary job failed; not rerunning."
  exit 0
fi
if ((other > 0)); then
  echo "Run $run attempt $attempt: $other job(s) failed for another reason; not rerunning."
  exit 0
fi
if ((attempt >= max)); then
  echo "::warning::Run $run had no runner on attempt $attempt, the last one allowed."
  exit 0
fi
if [[ "$event" == pull_request ]]; then
  # A branch can return to the same SHA while a retry waits.
  newest="$(gh api --method GET "repos/$repo/actions/workflows/$workflow_id/runs" \
    -f event=pull_request -f branch="$head_branch" -f per_page=1 --jq '.workflow_runs[0].id')"
  if [[ "$newest" != "$run" ]]; then
    echo "Run $run is not the latest PR run for $head_branch ($newest). Skipping."
    exit 0
  fi
fi
if [[ "$workflow_name" == CI && "$event" == push && "$head_branch" == main ]]; then
  newest="$(gh api --method GET "repos/$repo/actions/workflows/$workflow_id/runs" \
    -f event=push -f branch=main -f per_page=1 --jq '.workflow_runs[0].id')"
  if [[ "$newest" != "$run" ]]; then
    echo "Run $run is not the latest CI run on main ($newest), which tests its changes. Skipping."
    exit 0
  fi
fi
# A Nightly reruns whole: --failed keeps its finished decide job, which
# chose the commit when the run started, so a rerun could publish a commit
# main has since moved past. Run again, decide reads main's head anew.
rerun=(--failed)
if [[ "$workflow_name" == Nightly ]]; then
  # A dispatched Nightly is forced by default, which skips decide's check
  # of main's head: rerun later, it could publish a commit main has moved
  # past. Whoever dispatched it runs it again.
  if [[ "$event" == workflow_dispatch ]]; then
    echo "Run $run is a dispatched Nightly; not rerunning a build that may skip main's head check."
    exit 0
  fi
  rerun=()
fi
echo "Run $run attempt $attempt: $stuck job(s) never got a runner; rerunning ${rerun[*]:-the whole run}."
if [[ "${DRY_RUN:-0}" == 1 ]]; then
  echo "(dry run)"
  exit 0
fi
gh run rerun "$run" "${rerun[@]}" --repo "$repo"
