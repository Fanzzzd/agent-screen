#!/usr/bin/env bash
# Show a pull request's visual changes in its body: pictures of the app's
# surfaces at the base and at HEAD (`cargo e2e shots`), compared pixel by
# pixel (`cargo e2e shotdiff`). Runs on the e2e instance beside your own
# Agent Screen and makes 1 display per run of `shots`.
#
# Usage: apps/macos/scripts/pr-visual.sh [--pr N] [--base REF] [--only IDS] [--no-attach]
#
#   --pr N       the pull request to edit; the current branch's by default
#   --base REF   compare with REF instead of `git merge-base HEAD origin/main`
#   --only IDS   only these shots, comma-separated (`cargo e2e shots -- --list`)
#   --no-attach  edit the body only, attach no pictures
#
# The body gets a `| Surface | Before | After |` table between
# <!-- visual:begin --> and <!-- visual:end --> (shotdiff's pr-section.md),
# and `gh pr edit --attach` uploads each before and after picture, which
# is what .github/scripts/check-visual-evidence.sh asks for. With nothing
# changed it gets a Visual-exempt: line instead.
#
# The whole run holds /tmp/agent-screen-e2e.lock: the base build and the
# e2e app are one at a time. Base pictures are cached in
# ${AGENTSCREEN_SHOTS_DIR:-~/.factory/agent-screen/shots}/<base sha>. On a
# miss the base is built in a temporary detached worktree there with a
# shared target folder; the worktree and any half-written cache go when
# the script exits, on failure and interrupt too.
set -Eeuo pipefail

usage() {
  sed -n '7,12p' "$0" | sed 's/^# \{0,1\}//' >&2
  exit 2
}

given=("$@")
pr=""
base_ref=""
only=""
attach=1
for arg in "$@"; do
  [[ "$arg" == -h || "$arg" == --help ]] && usage
done
while [[ $# -gt 0 ]]; do
  case "$1" in
    --pr) pr="${2:?--pr needs a number}"; shift 2 ;;
    --base) base_ref="${2:?--base needs a ref}"; shift 2 ;;
    --only) only="${2:?--only needs ids}"; shift 2 ;;
    --no-attach) attach=0; shift ;;
    *) echo "unknown argument $1" >&2; usage ;;
  esac
done

e2e_lock=/tmp/agent-screen-e2e.lock
if [[ "${AGENTSCREEN_E2E_LOCKED-}" != 1 ]]; then
  # Run again under the lock. `shots` sees AGENTSCREEN_E2E_LOCKED=1 and
  # doesn't wait on it a second time.
  exec env AGENTSCREEN_E2E_LOCKED=1 lockf -k "$e2e_lock" "$0" ${given[@]+"${given[@]}"}
fi

export AGENTSCREEN_INSTANCE=e2e
root="$(git -C "$(dirname "$0")" rev-parse --show-toplevel)"
cd "$root"

work="$(mktemp -d "${TMPDIR:-/tmp}/pr-visual.XXXXXX")"
worktree=""
partial=""
cleanup() {
  local status=$?
  trap - EXIT INT TERM ERR
  if [[ -n "$worktree" ]]; then
    git -C "$root" worktree remove --force "$worktree" >/dev/null 2>&1 || true
    rm -rf "$worktree"
    git -C "$root" worktree prune >/dev/null 2>&1 || true
  fi
  if [[ -n "$partial" ]]; then
    rm -rf "$partial"
  fi
  if ((status != 0)); then
    echo "pr-visual: failed ($status); what it made so far is in $work" >&2
  fi
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'echo "pr-visual: line $LINENO: \"$BASH_COMMAND\" failed" >&2' ERR

if [[ -n "$base_ref" ]]; then
  base="$(git rev-parse "$base_ref^{commit}")"
else
  git fetch -q origin main || echo "note: couldn't fetch origin/main; using the local copy" >&2
  base="$(git merge-base HEAD origin/main)"
fi
head="$(git rev-parse HEAD)"
shots_root="${AGENTSCREEN_SHOTS_DIR:-$HOME/.factory/agent-screen/shots}"
mkdir -p "$shots_root"
only_args=()
if [[ -n "$only" ]]; then
  only_args=(--only "$only")
fi

# Builds take the shared build lock. A failed build stops the script
# (set -e): no run ever falls back to a bundle from another commit.
build() { CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=2 nice -n 19 lockf -k /tmp/agent-screen-build.lock "$@"; }
run_shots() { # checkout, output folder, [ids]
  local checkout="$1" out="$2" ids="${3-}"
  local args=(${only_args[@]+"${only_args[@]}"})
  [[ -n "$ids" ]] && args=(--only "$ids")
  cd "$checkout"
  build apps/macos/scripts/bundle.sh debug >/dev/null
  build cargo build -q -p agent-screen-tests --bin shots
  AGENTSCREEN_E2E_PREBUILT=1 cargo run -q -p agent-screen-tests --bin shots -- \
    --out "$out" ${args[@]+"${args[@]}"}
  cd "$root"
}
# The ids of --only the checkout's catalog has, comma-separated, written
# to the output file: `shots --list` needs neither the app nor the e2e
# instance. Called as a plain command, never in $(...), where set -e is
# off: a failed build or list stops the script instead of reading as a
# base with none of the shots.
known_ids() { # checkout, output file
  local checkout="$1" out="$2" list="$work/shots-list.txt" listed id known=()
  cd "$checkout"
  build cargo build -q -p agent-screen-tests --bin shots
  if ! cargo run -q -p agent-screen-tests --bin shots -- --list >"$list"; then
    echo "error: shots --list failed in $checkout" >&2
    return 1
  fi
  cd "$root"
  listed="$(sed '$d' "$list" | awk '{print $1}')"
  IFS=',' read -r -a wanted <<<"$only"
  for id in "${wanted[@]}"; do
    id="${id//[[:space:]]/}"
    [[ -n "$id" ]] && grep -qxF -- "$id" <<<"$listed" && known+=("$id")
  done
  (IFS=','; echo "${known[*]-}") >"$out"
}

# The base's pictures.
base_dir="$shots_root/$base"
if [[ -f "$base_dir/manifest.json" && -z "$only" ]]; then
  echo "base $base: cached pictures in $base_dir"
elif ! git cat-file -e "$base:tests/e2e/src/bin/shots.rs" 2>/dev/null; then
  echo "base $base has no shots script: every picture counts as new"
  base_dir="$work/base-none"
  mkdir -p "$base_dir"
else
  worktree="$(mktemp -d "$shots_root/worktree.XXXXXX")"
  git worktree add -q --detach "$worktree" "$base"
  # A stable target folder: later bases rebuild only what changed.
  # bundle.sh and the scripts read the checkout's own target folder.
  export CARGO_TARGET_DIR="$shots_root/target"
  mkdir -p "$CARGO_TARGET_DIR"
  ln -s "$CARGO_TARGET_DIR" "$worktree/target"
  partial="$(mktemp -d "$shots_root/.partial.$base.XXXXXX")"
  base_ids=""
  if [[ -n "$only" ]]; then
    # Shots the base lacks count as new: the base's app isn't built for
    # them, and none at all skips its build.
    known_ids "$worktree" "$work/base-ids.txt"
    base_ids="$(cat "$work/base-ids.txt")"
    if [[ "$base_ids" != "$only" ]]; then
      echo "base $base has ${base_ids:-none} of $only: the rest count as new"
    fi
  fi
  if [[ -z "$only" || -n "$base_ids" ]]; then
    run_shots "$worktree" "$partial" "$base_ids"
  fi
  unset CARGO_TARGET_DIR
  git worktree remove --force "$worktree"
  worktree=""
  if [[ -n "$only" ]]; then
    # A subset isn't cached.
    mv "$partial" "$work/base"
    partial=""
    base_dir="$work/base"
  elif [[ -f "$base_dir/manifest.json" ]]; then
    echo "base $base: another run cached it meanwhile; using that"
  else
    # An incomplete folder from a run cut short before this script
    # renamed atomically.
    if [[ -e "$base_dir" ]]; then
      rm -rf "$base_dir"
    fi
    # rename(2): the cache appears whole or not at all.
    mv "$partial" "$base_dir"
    partial=""
  fi
fi

# HEAD's pictures, then the comparison and the body's section.
head_dir="$work/head"
run_shots "$root" "$head_dir"
diff_dir="$work/diff"
build cargo build -q -p agent-screen-tests --bin shotdiff
cargo run -q -p agent-screen-tests --bin shotdiff -- "$base_dir" "$head_dir" --out "$diff_dir"
section="$diff_dir/pr-section.md"
echo "report: $diff_dir/report.md"
echo "section: $section (base $base, head $head)"

if [[ -z "$pr" ]]; then
  pr="$(gh pr view --json number -q .number 2>/dev/null || true)"
fi
if [[ -z "$pr" ]]; then
  echo "no pull request for this branch: the section is in $section" >&2
  exit 0
fi

# The full URL names the repository, so gh needs no checkout to edit it
# from the diff folder below.
pr_url="$(gh pr view "$pr" --json url --jq .url)"

# The body sits beside before/ and after/: gh reads the body's ./before/…
# and ./after/… references relative to its folder.
body="$diff_dir/body.md"
gh pr view "$pr" --json body -q .body >"$work/old-body.md"
/usr/bin/python3 -I - "$work/old-body.md" "$section" "$body" <<'PY'
import re, sys
old, section, out = sys.argv[1:]
text = open(old).read()
new = open(section).read().rstrip("\n")
pattern = re.compile(r"<!-- visual:begin -->.*?<!-- visual:end -->", re.S)
if pattern.search(text):
    text = pattern.sub(lambda _: new, text, count=1)
else:
    text = text.rstrip("\n") + ("\n\n" if text.strip() else "") + new
open(out, "w").write(text.rstrip("\n") + "\n")
PY

args=(--body-file body.md)
attachments=()
while IFS= read -r file; do
  [[ -n "$file" ]] && attachments+=("$file")
done <"$diff_dir/attachments.txt"
if ((${#attachments[@]} > 0)); then
  help="$(gh pr edit --help 2>&1 || true)"
  if ((attach == 0)); then
    echo "note: --no-attach: the table points at local pictures, so the PR evidence check fails until they're attached" >&2
  elif [[ "$help" != *--attach* ]]; then
    echo "error: this gh has no 'pr edit --attach'; update gh, or attach the pictures in $diff_dir by hand" >&2
    exit 1
  else
    for file in "${attachments[@]}"; do
      args+=(--attach "$file")
    done
  fi
fi
cd "$diff_dir"
gh pr edit "$pr_url" "${args[@]}"
echo "updated the visual section of PR #$pr (${#attachments[@]} pictures)"
