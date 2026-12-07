#!/usr/bin/env bash
# Checks that a pull request which changes what the app ships either adds
# a changeset or says, with a checked "Not needed" box, that users won't
# notice. Reads the description from PR_BODY and the changed paths, one
# per line, from stdin.
# Usage: PR_BODY="$(cat body.md)" check-changeset.sh < files.txt
set -euo pipefail

# Read every path first: an early exit would cut off the writer.
files="$(cat)"
app="$(grep -E '^(apps/macos|crates/(mcp|model|store))/(src|resources)/' <<<"$files" || true)"
if [[ -z "$app" ]]; then
  echo "No app source changed: no changeset needed."
  exit 0
fi

notes="$(grep -E '^\.changeset/[^/]+\.md$' <<<"$files" | grep -v '^\.changeset/README\.md$' || true)"
if [[ -n "$notes" ]]; then
  echo "Changeset: $(paste -sd' ' - <<<"$notes")"
  exit 0
fi

# A box inside an HTML comment or a code block isn't one GitHub shows.
visible="$(printf '%s\n' "${PR_BODY-}" | tr -d '\r' |
  perl -0pe 's/<!--.*?(?:-->|\z)//gs' |
  awk '/^[[:space:]]*(```|~~~)/ { fence = !fence; next } !fence')"
if grep -Eq '^[[:space:]]*[-*][[:space:]]+\[[xX]\][[:space:]]+Not needed' <<<"$visible"; then
  echo "Changeset marked not needed."
  exit 0
fi

if [[ "${GITHUB_ACTIONS-}" == true ]]; then
  echo "::error title=No changeset::The app changed without a changeset. Add .changeset/<slug>.md, or check \"Not needed\" in the description."
fi
cat >&2 <<MSG
The app changed, and the pull request has no changeset:
$(sed -n '1,10s/^/  /p' <<<"$app")

If users will notice the change, add .changeset/<slug>.md (or run
knope document-change):

  ---
  default: patch
  ---

  What users saw before, and what happens now.

default takes patch, minor or major.

If users won't notice it, check the box in the description:

  - [x] Not needed: users won't notice this change

Editing the description runs this check again.
MSG
exit 1
