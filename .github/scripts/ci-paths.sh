#!/usr/bin/env bash
# Decides whether a change needs the macOS build: lists the paths
# that changed between two commits, or reads them from stdin, one per
# line, and prints macos=true or macos=false for $GITHUB_OUTPUT. A rename
# lists its old and new path.
#
# The build is skipped only when every path is documentation the macOS job
# never reads. Any other path, or no path at all, runs it. When git fails,
# the script fails and prints no answer, even if git listed some paths.
# Usage: ci-paths.sh --event, ci-paths.sh <base> <head>, or ci-paths.sh < paths
set -euo pipefail

if [[ "${1:-}" == --event ]]; then
  if [[ "$GITHUB_EVENT_NAME" == pull_request ]]; then
    exec "$0" HEAD^1 HEAD
  fi
  if [[ "$GITHUB_EVENT_NAME" == push && "$GITHUB_REF" == refs/heads/main &&
        -n "${BEFORE:-}" && -n "${AFTER:-}" ]] &&
      git cat-file -e "$BEFORE^{commit}" 2>/dev/null &&
      git cat-file -e "$AFTER^{commit}" 2>/dev/null; then
    exec "$0" "$BEFORE" "$AFTER"
  fi
  echo macos=true
  exit 0
fi

if (($# == 2)); then
  list="$(git diff --name-only --no-renames "$1" "$2")"
  exec "$0" <<<"$list"
fi

# Files outside the crates that the macOS job's Rust tests read: the
# published tool and client lists (crates/mcp/src/tools/tests/
# published_lists.rs), the agent snippet (crates/mcp/tests/skill.rs) and
# the e2e script list (tests/e2e/src/manifest.rs). test-ci-paths.sh fails
# when such a test names a path this misses.
needs_build() {
  case "$1" in
    README.md | docs/clients.md | docs/DEVELOPMENT.md | docs/agents/* | skills/* | apps/website/public/*) return 0 ;;
  esac
  return 1
}

# Documentation, the website and the issue forms. Markdown counts anywhere
# outside the Rust sources, the vendored crates and skills/.
docs_only() {
  case "$1" in
    docs/* | apps/website/* | .github/ISSUE_TEMPLATE/*) return 0 ;;
    apps/macos/* | crates/* | vendor/* | skills/*) return 1 ;;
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
  if [[ -z "$build" ]] && { needs_build "$path" || ! docs_only "$path"; }; then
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
echo "Only documentation changed: the macOS build is skipped." >&2
echo macos=false
