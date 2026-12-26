#!/usr/bin/env bash
# Decides whether a change needs the macOS and Windows jobs: lists the
# paths that changed between two commits, or reads them from stdin, one per
# line, and prints macos=true or macos=false for $GITHUB_OUTPUT. A rename
# lists its old and new path.
#
# The jobs are skipped only when every path is one they never read. Linux
# checks run on every change, so a file only that job reads is skipped here:
# the docs and lists the tests of crates/mcp compare, the workflows, and the
# scripts Linux runs. Any other path, or no path at all, runs the jobs. When
# git fails, the script fails and prints no answer, even if git listed some
# paths.
# Usage: ci-paths.sh <base> <head>, or ci-paths.sh < paths
set -euo pipefail

if (($# == 2)); then
  list="$(git diff --name-only --no-renames "$1" "$2")"
  exec "$0" <<<"$list"
fi

# What the macOS and Windows jobs read, though it looks like documentation
# or CI plumbing: the e2e script list (tests/e2e/src/manifest.rs, which only
# macOS tests), the skill crates/mcp builds into the app, the workflow that
# defines the jobs and the scripts they run.
# test-ci-paths.sh fails when a job or a test reads a path this misses.
needs_build() {
  case "$1" in
    docs/DEVELOPMENT.md | skills/*) return 0 ;;
    .github/workflows/ci.yml) return 0 ;;
    .github/scripts/ci-paths.sh | .github/scripts/test-signing.sh) return 0 ;;
    .github/scripts/check-lint-ratchet.py | .github/scripts/ratchet_lib.py) return 0 ;;
    .github/scripts/check-deployment-target.sh) return 0 ;;
  esac
  return 1
}

# Documentation, the website, what Linux checks alone read, and the
# settings of tools no CI job builds with. Markdown counts anywhere outside
# the Rust sources and the vendored crates.
skips_build() {
  case "$1" in
    docs/* | .changeset/* | .claude-plugin/* | apps/website/* | server.json | glama.json) return 0 ;;
    .github/*) return 0 ;;
    tests/linux-e2e/* | fuzz/*) return 0 ;;
    .config/typos.toml | .coderabbit.yaml | turbo.json | package.json | pnpm-lock.yaml | pnpm-workspace.yaml) return 0 ;;
    apps/macos/* | crates/* | vendor/*) return 1 ;;
    *.md) return 0 ;;
  esac
  return 1
}

# Read to the end: exiting early would kill the writer with SIGPIPE, and
# under pipefail that fails the step.
any=0
build=''
while IFS= read -r path; do
  [[ -z "$path" ]] && continue
  any=1
  if [[ -z "$build" ]] && { needs_build "$path" || ! skips_build "$path"; }; then
    build="$path"
  fi
done
if [[ -n "$build" ]]; then
  echo "$build needs the macOS build." >&2
  echo macos=true
  exit 0
fi
if ((any == 0)); then
  echo "No changed path listed: run the macOS build." >&2
  echo macos=true
  exit 0
fi
echo "No changed path is one the macOS or Windows job reads: they are skipped." >&2
echo macos=false
