#!/usr/bin/env bash
# Tests rerun-unassigned.sh's verdict with a stand-in for gh that answers
# from the jobs and annotations each case gives. DRY_RUN keeps it from
# rerunning anything.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
script="$here/rerun-unassigned.sh"
fake="$(mktemp -d)"
trap 'rm -rf "$fake"' EXIT

# Use the script's --jq filters for run metadata, including same-SHA runs.
cat >"$fake/gh" <<'GH'
#!/usr/bin/env bash
case "$*" in
  *"/actions/workflows/ci.yml/runs "*)
    jq -n '{workflow_runs:[{id:1, run_attempt:2, status:"completed", conclusion:"failure",
      updated_at:(now - 1300 | todate)} | .,
      (.id=2 | .updated_at=(now - 1190 | todate)),
      (.id=4 | .conclusion="success"), (.id=5 | .status="in_progress"), (.id=6 | .run_attempt=6)]}' ;;
  *"/actions/workflows/9/runs "*)
    jq -r "${!#}" <<<"{\"workflow_runs\":[{\"id\":${FAKE_NEWEST:-1},\"head_sha\":\"abc\"}]}" ;;
  *"/actions/runs/1 "* | *"/actions/runs/1")
    jq -nr --argjson attempt "${FAKE_ATTEMPT:-1}" --arg event "${FAKE_EVENT:-push}" --arg name "${FAKE_NAME:-CI}" \
      --arg conclusion "${FAKE_CONCLUSION:-failure}" \
      '{id:1, run_attempt:$attempt, event:$event, head_sha:"abc", head_branch:"main",
        workflow_id:9, name:$name, status:"completed", conclusion:$conclusion} | '"${!#}" ;;
  # How many jobs the attempt has, whatever became of them.
  *"/jobs?per_page=1 "*) echo "${FAKE_TOTAL:-2}" ;;
  *"/attempts/1/jobs"*) printf '%b' "$FAKE_FIRST_JOBS" ;;
  *"/attempts/"[2-9]"/jobs"*) printf '%b' "$FAKE_SECOND_JOBS" ;;
  *"/check-runs/"*"/annotations"*)
    args="$*"
    id="${args#*check-runs/}"
    id="${id%%/*}"
    var="FAKE_NOTE_$id"
    printf '%s\n' "${!var-}"
    ;;
  *) echo "unexpected gh $*" >&2; exit 1 ;;
esac
GH
chmod +x "$fake/gh"

none='The job was not acquired by Runner of type hosted even after multiple attempts'
failed=0
expect() { # <name> <rerun|keep> <jobs, id TAB name per line> [id=note ...]
  local name="$1" want="$2" jobs="$3" got out
  shift 3
  local env=(PATH="$fake:$PATH" GITHUB_REPOSITORY=o/r DRY_RUN=1 FAKE_NAME="${FAKE_NAME:-CI}" FAKE_EVENT="${FAKE_EVENT:-push}"
    FAKE_CONCLUSION="${FAKE_CONCLUSION:-failure}" FAKE_TOTAL="${FAKE_TOTAL:-2}")
  if ((${FAKE_ATTEMPT:-1} >= 2)); then
    env+=(FAKE_FIRST_JOBS='99\told job\n' FAKE_SECOND_JOBS="$jobs")
  else
    env+=(FAKE_FIRST_JOBS="$jobs" FAKE_SECOND_JOBS='')
  fi
  for note in "$@"; do env+=("FAKE_NOTE_${note%%=*}=${note#*=}"); done
  out="$(env "${env[@]}" "$script" "${MODE:-1}" 2>&1)" || { echo "FAIL $name: the script failed: $out"; failed=1; return; }
  got=keep
  [[ "$out" == *"(dry run)"* ]] && got=rerun
  if [[ "$got" == "$want" && "$out" == *"${WANT_OUT:-}"* ]]; then
    echo "ok   $name"
  else
    echo "FAIL $name: want $want, got $got: $out"
    failed=1
  fi
}

WANT_OUT="no failed or cancelled job" expect "nothing failed" keep ""
# A newer run took its place in the concurrency group. A rerun would wait
# there again and cancel the newer one.
for event in workflow_run schedule; do
  FAKE_NAME=Nightly FAKE_EVENT="$event" FAKE_CONCLUSION=cancelled FAKE_TOTAL=0 \
    WANT_OUT="cancelled before any job started" expect \
    "a Nightly ($event) cancelled with 0 jobs" keep ""
done
expect "the macOS job had no runner" rerun '11\tmacOS build and tests\n' "11=$none"
expect "no runner, and the summary failed with it" rerun \
  '11\tmacOS build and tests\n12\tCI passed\n' "11=$none"
expect "only the summary had no runner" rerun '12\tCI passed\n' "12=$none"
expect "a test failed, and the summary with it" keep \
  '11\tmacOS build and tests\n12\tCI passed\n' "11=Process completed with exit code 101."
expect "only the summary failed" keep '12\tCI passed\n'
expect "no runner for one job, a failed step in another" keep \
  '11\tmacOS build and tests\n13\tLinux checks\n' "11=$none" "13=Process completed with exit code 1."
WANT_OUT="rerunning --failed" expect "a CI rerun keeps its passed jobs" rerun \
  '11\tmacOS build and tests\n' "11=$none"
# A Nightly reruns whole, so its decide job reads main's head again.
FAKE_NAME=Nightly WANT_OUT="rerunning the whole run" expect "a Nightly build had no runner" rerun \
  '21\tbuild\n' "21=$none"
FAKE_NAME=Nightly FAKE_EVENT=workflow_run WANT_OUT="rerunning the whole run" expect \
  "a Nightly CI triggered had no runner" rerun '21\tbuild\n' "21=$none"
# A dispatched Nightly may be forced past the head check: not rerun.
FAKE_NAME=Nightly FAKE_EVENT=workflow_dispatch expect "a dispatched Nightly had no runner" keep \
  '21\tbuild\n' "21=$none"

# Main has a newer run, which tests the same changes.
FAKE_NEWEST=3 WANT_OUT="not the latest CI run on main" expect "main's CI run a newer push replaced" keep \
  '11\tmacOS build and tests\n' "11=$none"
FAKE_NAME=Release FAKE_NEWEST=3 expect "a Release never yields to a newer push" rerun \
  '11\tbuild\n' "11=$none"

export FAKE_ATTEMPT=2
EXPECT_ATTEMPT=1 expect "stale completion cannot start the second retry" keep '11\tbuild\n' "11=$none"
EXPECT_ATTEMPT=2 FAKE_NAME=Release WANT_OUT="rerunning --failed" expect \
  "Release retries immediately and preserves passed jobs" rerun '11\tbuild\n' "11=$none"
EXPECT_ATTEMPT=2 FAKE_NAME=Nightly WANT_OUT="rerunning the whole run" expect \
  "Nightly retries immediately and rechecks the head" rerun '11\tbuild\n' "11=$none"
EXPECT_ATTEMPT=2 expect "CI retries immediately a second time" rerun '11\tbuild\n' "11=$none"
EXPECT_ATTEMPT=5 FAKE_ATTEMPT=5 expect "CI has a sixth attempt" rerun '11\tbuild\n' "11=$none"
EXPECT_ATTEMPT=6 FAKE_ATTEMPT=6 WANT_OUT="the last one allowed" expect "CI has no seventh attempt" keep \
  '11\tbuild\n' "11=$none"
EXPECT_ATTEMPT=3 FAKE_ATTEMPT=3 FAKE_NAME=Nightly WANT_OUT="the last one allowed" expect \
  "a Nightly has no fourth attempt" keep '21\tbuild\n' "21=$none"
MODE=--scheduled
expect "only the old failure with attempts left is eligible" rerun '11\tbuild\n' "11=$none"
FAKE_ATTEMPT=2 expect "the schedule still checks annotations" keep '11\tbuild\n' "11=test failed"
FAKE_EVENT=pull_request FAKE_NEWEST=1 expect "latest PR run" rerun '11\tbuild\n' "11=$none"
FAKE_EVENT=pull_request FAKE_NEWEST=3 WANT_OUT="not the latest" expect \
  "A to B to A supersedes the original run at the same SHA" keep '11\tbuild\n' "11=$none"
FAKE_ATTEMPT=3 expect "someone retried after the scan" keep '11\tbuild\n' "11=$none"

exit "$failed"
