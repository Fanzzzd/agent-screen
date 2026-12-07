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
# Base pictures are cached in ${AGENTSCREEN_SHOTS_DIR:-~/.factory/agent-screen/shots}/<base sha>.
# On a miss the base is built in a detached worktree there, with its own
# shared target folder, and the worktree is removed after.
set -euo pipefail

usage() {
  sed -n '7,12p' "$0" | sed 's/^# \{0,1\}//' >&2
  exit 2
}

pr=""
base_ref=""
only=""
attach=1
while [[ $# -gt 0 ]]; do
  case "$1" in
    --pr) pr="${2:?--pr needs a number}"; shift 2 ;;
    --base) base_ref="${2:?--base needs a ref}"; shift 2 ;;
    --only) only="${2:?--only needs ids}"; shift 2 ;;
    --no-attach) attach=0; shift ;;
    -h | --help) usage ;;
    *) echo "unknown argument $1" >&2; usage ;;
  esac
done

export AGENTSCREEN_INSTANCE=e2e
root="$(git -C "$(dirname "$0")" rev-parse --show-toplevel)"
cd "$root"

if [[ -n "$base_ref" ]]; then
  base="$(git rev-parse "$base_ref^{commit}")"
else
  git fetch -q origin main || echo "note: couldn't fetch origin/main; using the local copy" >&2
  base="$(git merge-base HEAD origin/main)"
fi
head="$(git rev-parse HEAD)"
shots_root="${AGENTSCREEN_SHOTS_DIR:-$HOME/.factory/agent-screen/shots}"
mkdir -p "$shots_root"
work="$(mktemp -d /tmp/pr-visual.XXXXXX)"
only_args=()
[[ -n "$only" ]] && only_args=(--only "$only")

# Builds take the shared build lock; runs of the e2e instance its own.
build() { CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=2 nice -n 19 lockf /tmp/agent-screen-build.lock "$@"; }
shots() { # checkout, output folder
  (
    cd "$1"
    build apps/macos/scripts/bundle.sh debug >/dev/null
    build cargo build -q -p agent-screen-tests --bin shots
    AGENTSCREEN_E2E_PREBUILT=1 lockf /tmp/agent-screen-e2e.lock \
      cargo run -q -p agent-screen-tests --bin shots -- --out "$2" ${only_args[@]+"${only_args[@]}"}
  )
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
  [[ -n "$only" ]] && base_dir="$work/base"
  worktree="$shots_root/worktree"
  # A stable path and target folder: later bases rebuild only what changed.
  export CARGO_TARGET_DIR="$shots_root/target"
  mkdir -p "$CARGO_TARGET_DIR"
  git worktree remove --force "$worktree" 2>/dev/null || true
  git worktree add -q --detach "$worktree" "$base"
  # bundle.sh and the scripts read the checkout's own target folder.
  ln -s "$CARGO_TARGET_DIR" "$worktree/target"
  status=0
  shots "$worktree" "$base_dir.partial" || status=$?
  git worktree remove --force "$worktree"
  unset CARGO_TARGET_DIR
  if [[ $status -ne 0 ]]; then
    echo "error: shots failed at the base ($status); its output is in $base_dir.partial" >&2
    exit 1
  fi
  rm -rf "$base_dir"
  mv "$base_dir.partial" "$base_dir"
fi

# HEAD's pictures, then the comparison.
head_dir="$work/head"
shots "$root" "$head_dir" || {
  echo "error: shots failed at HEAD; its output is in $head_dir" >&2
  exit 1
}
diff_dir="$work/diff"
status=0
build cargo build -q -p agent-screen-tests --bin shotdiff
cargo run -q -p agent-screen-tests --bin shotdiff -- "$base_dir" "$head_dir" --out "$diff_dir" || status=$?
if [[ $status -ne 0 ]]; then
  echo "error: shotdiff failed ($status)" >&2
  exit 1
fi

# The body's section, from report.json.
section="$work/section.md"
attachments="$work/attachments.txt"
/usr/bin/python3 -I - "$diff_dir/report.json" "$base" "$head" "$section" "$attachments" "$head_dir" "$diff_dir" <<'PY'
import json, os, sys
report, base, head, section, attachments, head_dir, diff_dir = sys.argv[1:]
data = json.load(open(report))
rows = [r for r in data["rows"] if r["status"] != "same"]
s = data["summary"]
lines = ["<!-- visual:begin -->"]
if not rows:
    lines.append(
        f"Visual-exempt: no surface changed ({s['same']} pictures compared with {base[:9]})"
    )
    files = []
else:
    lines += [
        "### Visual changes",
        "",
        f"{s['changed']} changed, {s['new']} new, {s['removed']} removed, {s['same']} same, "
        f"from {base[:9]} to {head[:9]}.",
        "",
        "| Surface | Status | Changed pixels |",
        "| --- | --- | --- |",
    ]
    files = []
    for r in rows[:24]:
        lines.append(f"| `{r['file']}` | {r['status']} | {r['changed_pixels']} |")
        if r["status"] != "removed":
            files.append(os.path.join(head_dir, r["file"]))
        if r.get("diff"):
            files.append(os.path.join(diff_dir, r["diff"]))
    if len(rows) > 24:
        lines.append(f"\n{len(rows) - 24} more in report.md")
lines.append("<!-- visual:end -->")
open(section, "w").write("\n".join(lines) + "\n")
open(attachments, "w").write("\n".join(files) + ("\n" if files else ""))
PY

echo "report: $diff_dir/report.md"
if [[ -z "$pr" ]]; then
  pr="$(gh pr view --json number -q .number 2>/dev/null || true)"
fi
if [[ -z "$pr" ]]; then
  echo "no pull request for this branch: the section is in $section" >&2
  exit 0
fi

body="$work/body.md"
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

args=(--body-file "$body")
if [[ $attach -eq 1 && -s "$attachments" ]]; then
  if gh pr edit --help 2>&1 | grep -q -- '--attach'; then
    while IFS= read -r file; do
      args+=(--attach "$file")
    done <"$attachments"
  else
    echo "note: this gh has no 'pr edit --attach'; the pictures stay in $work" >&2
  fi
fi
gh pr edit "$pr" "${args[@]}"
echo "updated the visual section of PR #$pr"
