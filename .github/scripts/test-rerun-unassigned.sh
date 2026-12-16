#!/usr/bin/env bash
# Tests rerun-unassigned.sh's verdict with a stand-in for gh that answers
# from the jobs and annotations each case gives. DRY_RUN keeps it from
# rerunning anything.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
script="$here/rerun-unassigned.sh"
fake="$(mktemp -d)"
trap 'rm -rf "$fake"' EXIT

# The stand-in prints what gh would print after its --jq filter.
cat >"$fake/gh" <<'GH'
#!/usr/bin/env bash
case "$*" in
  *"/actions/workflows/"*".yml/runs "*)
    if [[ "$*" == *"/${FAKE_WORKFLOW:-ci}.yml/runs "* ]]; then
      jq -n '{workflow_runs:[{id:1, run_attempt:2, status:"completed", conclusion:"failure",
        updated_at:(now - 1300 | todate)} | .,
        (.id=2 | .updated_at=(now - 1190 | todate)), (.id=3 | .run_attempt=3),
        (.id=4 | .conclusion="success"), (.id=5 | .status="in_progress"), (.id=6 | .run_attempt=1)]}'
    else
      echo '{"workflow_runs":[]}'
    fi ;;
  *"/actions/workflows/9/runs "*) echo "${FAKE_NEWEST:-abc}" ;;
  *"/actions/runs/1 "* | *"/actions/runs/1")
    printf '%s\t%s\tabc\tmain\t9\t%s\tcompleted\tfailure\n' "${FAKE_ATTEMPT:-1}" "${FAKE_EVENT:-push}" "${FAKE_NAME:-CI}" ;;
  *"/attempts/1/jobs"* | *"/attempts/2/jobs"*) printf '%b' "$FAKE_JOBS" ;;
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
  local env=(PATH="$fake:$PATH" GITHUB_REPOSITORY=o/r DRY_RUN=1 FAKE_JOBS="$jobs" FAKE_NAME="${FAKE_NAME:-CI}" FAKE_EVENT="${FAKE_EVENT:-push}")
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

expect "nothing failed" keep ""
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

FAKE_ATTEMPT=2 expect "completion cannot start the second retry" keep '11\tbuild\n' "11=$none"
MODE=--scheduled
export FAKE_ATTEMPT=2
expect "only the old second failure is eligible" rerun '11\tbuild\n' "11=$none"
expect "the schedule still checks annotations" keep '11\tbuild\n' "11=test failed"
FAKE_EVENT=pull_request FAKE_NEWEST=def expect "a newer push superseded the PR" keep '11\tbuild\n' "11=$none"
FAKE_ATTEMPT=3 expect "someone retried after the scan" keep '11\tbuild\n' "11=$none"
FAKE_WORKFLOW=release FAKE_NAME=Release WANT_OUT="rerunning --failed" expect \
  "the schedule preserves passed release jobs" rerun '11\tbuild\n' "11=$none"
FAKE_WORKFLOW=nightly FAKE_NAME=Nightly WANT_OUT="rerunning the whole run" expect \
  "the schedule rechecks the nightly head" rerun '11\tbuild\n' "11=$none"

exit "$failed"
