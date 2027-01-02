#!/usr/bin/env bash
# Starts a new worktree's target/ with the third-party builds of another
# worktree, so Cargo compiles only this repository's crates there.
#
# Usage: seed-target.sh
#
# The copies are APFS clones: they take seconds and almost no disk space until
# one side changes. Cargo still checks each against Cargo.lock, features and
# flags, and builds what doesn't match. Crates whose source is in this
# repository, vendor/ included, stay behind: Cargo judges those by file times,
# which say nothing across worktrees.
#
# It does nothing outside macOS, outside a linked worktree, off APFS, when
# target/ exists, when CARGO_TARGET_DIR points elsewhere, or when no other
# worktree has a build by the same toolchain that Cargo isn't using.
# `pnpm install` runs it (package.json, prepare).
set -euo pipefail

[[ "$(uname)" == Darwin && -z "${CARGO_TARGET_DIR:-}" ]] || exit 0
cd "$(dirname "$0")/../../.."
root="$PWD"
[[ "$(git rev-parse --absolute-git-dir 2>/dev/null)" == */worktrees/* && ! -e target ]] || exit 0

if [[ "${1:-}" == --clone-from ]]; then
  # Runs under the source's Cargo lock, so no build changes it meanwhile.
  source="$2" into="$3"
  ours=(! -name 'agent-screen*')
  for crate in vendor/*/; do
    ours+=(! -name "$(basename "$crate")")
  done
  mkdir -p "$into/debug/build"
  for file in .rustc_info.json CACHEDIR.TAG; do
    [[ ! -e "$source/$file" ]] || cp -p "$source/$file" "$into/"
  done
  find "$source/debug/build" -mindepth 1 -maxdepth 1 "${ours[@]}" -print0 |
    xargs -0 -J % cp -cpR % "$into/debug/build/"
  exit 0
fi

device="$(df "$root" | awk 'END { print $1 }')"
mount | grep -q "^$device on .* (apfs[,)]" || exit 0

# Other worktrees' builds, the one that changed last first.
builds() {
  local worktree built
  git worktree list --porcelain | sed -n 's/^worktree //p' | while IFS= read -r worktree; do
    built="$worktree/target/debug"
    [[ "$worktree" != "$root" && -e "$built/.cargo-build-lock" && -d "$built/build" ]] || continue
    [[ "$(stat -f %d "$built")" == "$(stat -f %d "$root")" ]] || continue
    cmp -s "$worktree/rust-toolchain.toml" rust-toolchain.toml || continue
    printf '%s %s\n' "$(stat -f %m "$built")" "$worktree/target"
  done | sort -rn | cut -d' ' -f2-
}

into=""
trap 'rm -rf "$into"' EXIT
while IFS= read -r source; do
  into="$(mktemp -d "$root/target.seed.XXXXXX")"
  if lockf -k -s -t 0 "$source/debug/.cargo-build-lock" "$0" --clone-from "$source" "$into"; then
    [[ ! -e target ]] || exit 0
    mv "$into" target
    echo "seed-target: cloned third-party builds from $source"
    exit 0
  fi
  echo "seed-target: skipped $source: Cargo is building there, or the copy failed"
  rm -rf "$into"
done < <(builds)
