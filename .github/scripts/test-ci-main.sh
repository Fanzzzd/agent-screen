#!/usr/bin/env bash
# Tests what CI does on main without a Mac: ci-main-paths.sh,
# cancel-superseded.sh and prune-caches.sh, with a stand-in for gh that
# runs their own --jq filters on canned answers. Also checks that the
# crates whose tests the macOS job leaves to Linux and Windows have no
# macOS code.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
export GITHUB_REPOSITORY=o/r FAKE="$work"

mkdir "$work/bin"
cat >"$work/bin/gh" <<'GH'
#!/usr/bin/env bash
filter=.
args="$*"
while (($#)); do
  [[ "$1" == --jq ]] && filter="$2"
  shift
done
case "$args" in
  *"-X "*) echo "$args" >>"$FAKE/calls" ;;
  *"/workflows/ci.yml/runs"*) jq -r "$filter" "$FAKE/runs.json" ;;
  *"/jobs?"*) id="${args#*actions/runs/}"; jq -r "$filter" "$FAKE/jobs-${id%%/*}.json" ;;
  *"/actions/caches?"*) jq -r "$filter" "$FAKE/caches.json" ;;
  *) echo "unexpected gh $args" >&2; exit 1 ;;
esac
GH
chmod +x "$work/bin/gh"
export PATH="$work/bin:$PATH"

failed=0
expect() { # name, want, got
  if [[ "$2" == "$3" ]]; then echo "ok   $1"; else echo "FAIL $1: want '$2', got '$3'"; failed=1; fi
}

# ci-main-paths.sh: a, b (code), c (docs), and a commit off main.
git init -q -b main "$work/repo"
cd "$work/repo"
git config user.email t@example.com
git config user.name t
commit() { mkdir -p "$(dirname "$1")"; echo "$RANDOM$RANDOM" >>"$1"; git add .; git commit -qm x; git rev-parse HEAD; }
a="$(commit crates/a.rs)"
b="$(commit crates/a.rs)"
c="$(commit docs/a.md)"
git switch -qc other "$a"
off="$(commit crates/b.rs)"
green() { jq -n '{workflow_runs: [$ARGS.positional[] | {head_sha: .}]}' --args "$@" >"$work/runs.json"; }
answer() { "$here/ci-main-paths.sh" "$1" 2>/dev/null; }
green "$b" "$a"
expect "docs after a green commit skip the Mac" macos=false "$(answer "$c")"
green "$a"
expect "docs after code CI never passed run it" macos=true "$(answer "$c")"
green "$off" "$b"
expect "a green commit off main's history is passed over" macos=false "$(answer "$c")"
green
expect "no green commit runs it" macos=true "$(answer "$c")"
cd "$root"

# cancel-superseded.sh, for run 50.
jq -n '{workflow_runs: [
  {id: 60, status: "queued"}, {id: 50, status: "in_progress"}, {id: 41, status: "in_progress"},
  {id: 42, status: "in_progress"}, {id: 43, status: "in_progress"}, {id: 44, status: "in_progress"},
  {id: 45, status: "completed"}]}' >"$work/runs.json"
job() { jq -n --arg s "$2" --argjson r "$3" '{jobs: [{name: "Linux checks", status: "queued", runner_id: 0},
  {name: "macOS build and tests", status: $s, runner_id: $r}]}' >"$work/jobs-$1.json"; }
job 60 queued 0
job 50 queued 0
job 41 queued null
job 42 in_progress 7
job 43 completed 7
jq -n '{jobs: [{name: "Changed paths", status: "queued"}]}' >"$work/jobs-44.json"
: >"$work/calls"
"$here/cancel-superseded.sh" 50 >/dev/null
expect "only the older run no Mac took is cancelled" "repos/o/r/actions/runs/41/cancel" "$(grep -oE 'repos/[^ ]*' "$work/calls")"

# prune-caches.sh
jq -n '
  def c($id; $ref; $key; $at): {id: $id, ref: $ref, key: $key, version: (if $id == 8 then "w" else "v" end), created_at: $at, size_in_bytes: 1e9};
  {actions_caches: [
    c(1; "refs/heads/main"; "v0-rust-rust-Darwin-arm64-11111111-aaaaaaaa"; "2026-12-01T00:00:00Z"),
    c(2; "refs/heads/main"; "v0-rust-rust-Darwin-arm64-11111111-bbbbbbbb"; "2026-12-03T00:00:00Z"),
    c(3; "refs/heads/main"; "v0-rust-rust-Darwin-arm64-22222222-aaaaaaaa"; "2026-12-02T00:00:00Z"),
    c(4; "refs/heads/main"; "v0-rust-release-Darwin-arm64-22222222-aaaaaaaa"; "2026-12-01T00:00:00Z"),
    c(5; "refs/heads/main"; "node-cache-Linux-x64-pnpm-1"; "2026-12-01T00:00:00Z"),
    c(6; "refs/pull/9/merge"; "node-cache-Linux-x64-pnpm-1"; "2026-12-02T00:00:00Z"),
    c(7; "refs/pull/9/merge"; "node-cache-Linux-x64-pnpm-2"; "2026-12-02T00:00:00Z"),
    c(8; "refs/pull/9/merge"; "node-cache-Linux-x64-pnpm-1"; "2026-12-02T00:00:00Z")]}' >"$work/caches.json"
: >"$work/calls"
"$here/prune-caches.sh" >/dev/null
expect "old keys on main and a pull request's copy are deleted" "1 6" "$(grep -oE '[0-9]+$' "$work/calls" | tr '\n' ' ' | sed 's/ $//')"

# The crates whose tests macOS runs only for a nightly and the release
# branch. apps/linux may name macOS in the message its other build prints.
excluded="$(grep -oE -- '--exclude agent-screen-[a-z]+' "$root/.github/workflows/ci.yml" | sed 's/.*agent-screen-//' | sort | tr '\n' ' ')"
expect "the crates left to other jobs" "linux model ui windows " "$excluded"
macos="$(grep -rnE --include='*.rs' --include=Cargo.toml 'target_os *= *"macos"|target_vendor *= *"apple"' \
  "$root/crates/model" "$root/crates/ui" "$root/apps/linux" "$root/apps/windows" || true)"
expect "they have no macOS code" "" "$macos"
for crate in model ui; do
  grep -qE "nextest run .*-p agent-screen-$crate( |\$)" "$root/.github/workflows/ci.yml" ||
    { echo "FAIL no job in ci.yml tests agent-screen-$crate"; failed=1; }
done

exit "$failed"
