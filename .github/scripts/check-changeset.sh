#!/usr/bin/env bash
# Checks that a pull request which changes what the app ships either adds
# a changeset or says, with a checked "Not needed" box, that users won't
# notice. Reads the description from PR_BODY and the changed files from
# stdin, one per line: status, path and a rename's old path, separated by
# tabs, as pr-evidence.yml writes them from the GitHub API. A line with no
# tab is a bare path and counts as modified.
# Usage: PR_BODY="$(cat body.md)" check-changeset.sh < files.tsv
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
app_re='^(apps/(macos|linux|windows)|crates/(mcp|model|store|ui|colorsync))/(src|resources|assets|native)/'
note_re='^\.changeset/[^/]+\.md$'

# Read every line first: an early exit would cut off the writer.
# A rename touches both paths. Only a file that is there after the pull
# request counts as its changeset: a deleted one, or one renamed out of
# .changeset/, doesn't.
app=''
notes=''
while IFS= read -r line || [[ -n "$line" ]]; do
  [[ -n "$line" ]] || continue
  if [[ "$line" == *$'\t'* ]]; then
    IFS=$'\t' read -r status path old <<<"$line"
  else
    status=modified path="$line" old=''
  fi
  for p in "$path" "${old-}"; do
    if [[ -n "$p" && "$p" =~ $app_re ]]; then app+="$p"$'\n'; fi
  done
  if [[ "$status" != removed && "$path" =~ $note_re && "$path" != .changeset/README.md ]]; then
    notes+="$path"$'\n'
  fi
done
app="${app%$'\n'}"
notes="${notes%$'\n'}"

if [[ -z "$app" ]]; then
  echo "No app source changed: no changeset needed."
  exit 0
fi

if [[ -n "$notes" ]]; then
  echo "Changeset: $(paste -sd' ' - <<<"$notes")"
  exit 0
fi

# A box inside an HTML comment or a code block isn't one GitHub shows.
visible="$(printf '%s\n' "${PR_BODY-}" | "$here/visible-markdown.sh")"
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
