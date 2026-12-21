#!/usr/bin/env bash
# Extracts a version's section from CHANGELOG.md, promotes subheadings one level
# (### -> ##, matching knope's release body), and appends the release footer.
# Usage: release-notes.sh <version> [changelog] [footer]
set -euo pipefail

if (($# < 1 || $# > 3)); then
  echo "Usage: $0 <version> [changelog] [footer]" >&2
  exit 2
fi

version="$1"
changelog="${2:-CHANGELOG.md}"
footer="${3:-.github/release-footer.md}"

[[ -n "$version" ]] || { echo "::error::version must not be empty" >&2; exit 1; }
[[ -f "$changelog" ]] || { echo "::error::changelog not found: $changelog" >&2; exit 1; }

notes="$(awk -v ver="$version" '
  BEGIN { in_section = 0; found = 0; in_fence = 0 }
  { sub(/\r$/, "") }
  /^##[[:space:]]+/ {
    if (in_section) { exit }
    heading = $0
    sub(/^##[[:space:]]+/, "", heading)
    if (heading == ver || index(heading, ver " ") == 1 || index(heading, ver "(") == 1) {
      in_section = 1
      found = 1
    }
    next
  }
  in_section {
    if ($0 ~ /^```/) { in_fence = !in_fence }
    line = $0
    if (!in_fence && line ~ /^###+[[:space:]]/) {
      sub(/^#/, "", line)
    }
    lines[++n] = line
  }
  END {
    if (!found) { exit 3 }
    start = 1
    while (start <= n && lines[start] ~ /^[[:space:]]*$/) { start++ }
    end = n
    while (end >= start && lines[end] ~ /^[[:space:]]*$/) { end-- }
    if (start > end) { exit 4 }
    for (i = start; i <= end; i++) {
      print lines[i]
    }
  }
' "$changelog")" || {
  status=$?
  if ((status == 3)); then
    echo "::error::no section for $version in $changelog" >&2
  elif ((status == 4)); then
    echo "::error::empty section for $version in $changelog" >&2
  fi
  exit 1
}

if [[ -f "$footer" ]] && [[ -s "$footer" ]]; then
  printf '%s\n\n%s\n' "$notes" "$(cat "$footer")"
else
  printf '%s\n' "$notes"
fi
