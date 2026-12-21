#!/usr/bin/env bash
# Creates a stable GitHub release with a linked Announcements discussion,
# falling back to creating the release without --discussion-category when
# GITHUB_TOKEN hits GitHub's integration permission restriction
# (HTTP 403: Resource not accessible by integration).
# Usage: release-create.sh <version> <dmg_path> <target_sha> <notes_file> [discussion_category]
set -euo pipefail

if (($# < 4 || $# > 5)); then
  echo "Usage: $0 <version> <dmg_path> <target_sha> <notes_file> [discussion_category]" >&2
  exit 2
fi

version="$1"
dmg="$2"
target="$3"
notes_file="$4"
category="${5:-Announcements}"
tag="v$version"

[[ -n "$version" ]] || { echo "::error::version must not be empty" >&2; exit 1; }
[[ -f "$dmg" ]] || { echo "::error::DMG not found: $dmg" >&2; exit 1; }
[[ -n "$target" ]] || { echo "::error::target commit must not be empty" >&2; exit 1; }
[[ -f "$notes_file" ]] || { echo "::error::release notes not found: $notes_file" >&2; exit 1; }
[[ -n "$category" ]] || { echo "::error::discussion category must not be empty" >&2; exit 1; }

tmp_dir="${RUNNER_TEMP:-${TMPDIR:-/tmp}}"
err_file="$(mktemp "${tmp_dir%/}/release-create.XXXXXX")"
view_err_file="$(mktemp "${tmp_dir%/}/release-view.XXXXXX")"
trap 'rm -f "$err_file" "$view_err_file"' EXIT

status=0
gh release create "$tag" "$dmg" \
  --target "$target" \
  --title "Agent Screen $version" \
  --notes-file "$notes_file" \
  --discussion-category "$category" 2> "$err_file" || status=$?

if [[ -s "$err_file" ]]; then
  cat "$err_file" >&2
fi

if ((status == 0)); then
  exit 0
fi

# Retry without --discussion-category only when stderr reports the GITHUB_TOKEN
# integration 403 rejection and gh release view explicitly confirms the release
# does not exist (not an inconclusive API or network error).
if ! grep -Eq 'Resource not accessible by integration|HTTP 403|403 Forbidden' "$err_file"; then
  exit "$status"
fi

view_status=0
gh release view "$tag" > /dev/null 2> "$view_err_file" || view_status=$?

if ((view_status == 0)); then
  exit "$status"
fi

if grep -Eiq 'release not found|HTTP 404|404 Not Found' "$view_err_file"; then
  echo "::warning::gh release create with --discussion-category \"$category\" failed under GITHUB_TOKEN (HTTP 403 / integration restriction); retrying without --discussion-category."
  gh release create "$tag" "$dmg" \
    --target "$target" \
    --title "Agent Screen $version" \
    --notes-file "$notes_file"
  exit 0
fi

if [[ -s "$view_err_file" ]]; then
  cat "$view_err_file" >&2
fi
echo "::error::Could not confirm whether $tag exists after HTTP 403; refusing to retry release creation." >&2
exit "$status"
