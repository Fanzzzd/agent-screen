#!/usr/bin/env bash
# Checks that a pull request which adds many more source lines than it
# removes says why, on a visible line of its description:
#   Growth: <which existing path was considered, and why it can't carry this>
# Reads the description from PR_BODY and the changed files from stdin, one
# per line: added lines, removed lines and path, separated by tabs, as
# `git diff --numstat` and pr-evidence.yml write them.
# Usage: PR_BODY="$(cat body.md)" check-pr-growth.sh < numstat.tsv
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
limit=1000
min_reason=40

net="$(awk -F'\t' '$3 ~ /\.(rs|swift|m|mm|h|c)$/ && $3 !~ /^vendor\// { n += $1 - $2 } END { print n + 0 }')"
if ((net <= limit)); then
  echo "Net source lines: $net, within $limit."
  exit 0
fi

visible="$(printf '%s\n' "${PR_BODY-}" | "$here/visible-markdown.sh")"
reason="$(sed -nE 's/^Growth:[[:space:]]+(.*[^[:space:]])[[:space:]]*$/\1/p' <<<"$visible" | head -1)"
if ((${#reason} >= min_reason)); then
  echo "Net source lines: $net. Growth: $reason"
  exit 0
fi

message="This pull request adds $net net source lines, over $limit. Extend an existing path, delete what it replaces, or split it. If it must grow, add a line of at least $min_reason characters to the description: 'Growth: <which existing path you considered, and why it can't carry this>'."
[[ "${GITHUB_ACTIONS-}" != true ]] || echo "::error title=Too much new code::$message"
echo "$message" >&2
exit 1
