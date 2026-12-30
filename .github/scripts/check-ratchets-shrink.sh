#!/usr/bin/env bash
# Ratchets only shrink: compared with base revision <base>, a pull request
# may lower a budget, never add an entry or raise one.
#
# usage: check-ratchets-shrink.sh <base>
#
# A ratchet the base revision doesn't have yet is skipped: the pull request
# that adds it has nothing to shrink from. Once the base has it, every later
# pull request is compared with it. RATCHET_CHECKERS names the directory of
# the check-*.py scripts (default: this script's own), for the self-test.
set -euo pipefail

base_rev="${1:?usage: check-ratchets-shrink.sh <base>}"
checkers="${RATCHET_CHECKERS:-$(cd "$(dirname "$0")" && pwd)}"

git rev-parse --verify --quiet "$base_rev^{commit}" >/dev/null || {
  echo "error: base revision $base_rev not found" >&2
  exit 1
}

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# <ratchet path> <checker> [checker args...]
compare() {
  local path="$1" checker="$2"
  shift 2
  local copy
  copy="$tmp/$(basename "$path")"
  if ! git cat-file -e "$base_rev:$path" 2>/dev/null; then
    echo "skip $path: the base has no copy yet"
    return 0
  fi
  git show "$base_rev:$path" > "$copy"
  "$checkers/$checker" --base-ratchet "$copy" "$@"
}

compare .github/scripts/file-lines-ratchet.txt check-file-lines.py
compare .config/lint-ratchet.txt check-lint-ratchet.py --base-only

architecture=.github/scripts/check-architecture.py
if git show "$base_rev:$architecture" > "$tmp/base-architecture.py" 2>/dev/null; then
  compare .config/architecture-ratchet.txt check-architecture.py --base-script "$tmp/base-architecture.py"
else
  compare .config/architecture-ratchet.txt check-architecture.py
fi
