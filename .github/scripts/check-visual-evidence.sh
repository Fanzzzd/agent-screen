#!/usr/bin/env bash
# Checks that a pull request which changes the app's UI shows the change:
# a Before and After table of screenshots hosted on GitHub, or a
# Visual-exempt: line that says why nothing visible changed.
# Reads the description from PR_BODY and the changed paths, one per line,
# from stdin. pr-evidence.yml passes a rename's old path too.
# Usage: PR_BODY="$(cat body.md)" check-visual-evidence.sh < files.txt
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"

# Read every path first: an early exit would cut off the writer.
files="$(cat)"
ui="$(grep -E '^(apps/(macos|linux|windows)/(src/ui|assets)/|apps/macos/resources/(AppIcon\.icon/.+|AppIcon\.icns|Assets\.car)$|crates/ui/(src|assets)/)' <<<"$files" || true)"
if [[ -z "$ui" ]]; then
  echo "No file under apps/{macos,linux,windows}/{src/ui,assets}, apps/macos/resources/{AppIcon.icon,AppIcon.icns,Assets.car}, or crates/ui/{src,assets} changed: no screenshots needed."
  exit 0
fi

# What GitHub renders: no fenced code blocks and no HTML comments.
visible="$(printf '%s\n' "${PR_BODY-}" | "$here/visible-markdown.sh")"

# The path after the host's prefix must hold something besides a query or
# a fragment: .../assets/?x alone names no image.
url_re='https://(github\.com/user-attachments/assets/|user-images\.githubusercontent\.com/|private-user-images\.githubusercontent\.com/)[^][:space:]?#()<>"'"'"'|]+([?#][^][:space:]()<>"'"'"'|]*)?'
# The first GitHub-hosted URL in a cell, without its query and fragment:
# asset?a=1 and asset?a=2 are the same image.
first_url() {
  local u
  u="$(grep -Eo "$url_re" <<<"$1" | sed -n 1p || true)"
  printf '%s' "${u%%[?#]*}"
}
trim() {
  local s="$1"
  s="${s#"${s%%[![:space:]]*}"}"
  printf '%s' "${s%"${s##*[![:space:]]}"}"
}
# A cell's text without emphasis marks and HTML tags: <span></span> is empty.
plain() { trim "$(tr -d '`*_~' <<<"$1" | sed 's/<[^>]*>//g')"; }

shopt -s nocasematch
header_re='^[[:space:]]*\|?[[:space:]]*Surface[[:space:]]*\|[[:space:]]*Before[[:space:]]*\|[[:space:]]*After[[:space:]]*\|?[[:space:]]*$'
# Exactly 3 cells, one per header column, as GFM requires.
delim_re='^[[:space:]]*\|?[[:space:]]*:?-+:?[[:space:]]*(\|[[:space:]]*:?-+:?[[:space:]]*){2}\|?[[:space:]]*$'
# GFM ends a table at a blank line or at a line that starts another block
# (a heading, quote, list, rule or, with no pipe, an HTML block). Any
# other line, with or without a pipe, is one of its rows.
block_re='^ {0,3}([#>]|[-*+]([[:space:]]|$)|[0-9]+[.)]([[:space:]]|$)|(\*[[:space:]]*){3,}$|(_[[:space:]]*){3,}$|<[^|]*$)'

# Every row of every table must hold up, not only the first good one: a
# surface listed without its screenshots fails the check.
state=none # none, header (delimiter row next), rows
tables=0
rows=0
shown=''
problems=''
while IFS= read -r line; do
  if [[ "$line" =~ ^Visual-exempt:[[:space:]]+(.*)$ ]]; then
    reason="$(trim "${BASH_REMATCH[1]}")"
    if ((${#reason} >= 10)); then
      echo "Visual-exempt: $reason"
      exit 0
    fi
    problems+="  - The Visual-exempt reason \"$reason\" is shorter than 10 characters."$'\n'
    continue
  fi

  if [[ "$line" =~ $header_re ]]; then
    state=header
    continue
  fi
  case "$state" in
    header)
      if [[ "$line" =~ $delim_re ]]; then
        state=rows
        tables=$((tables + 1))
      else
        state=none
      fi
      continue
      ;;
    rows)
      if [[ "$line" =~ ^[[:space:]]*$ || "$line" =~ $block_re ]]; then
        state=none
        continue
      fi
      ;;
    *) continue ;;
  esac

  rows=$((rows + 1))
  row="$(trim "$line")"
  row="${row#|}"
  row="${row%|}"
  surface='' before='' after=''
  IFS='|' read -r surface before after _ <<<"$row" || true
  surface="$(plain "$surface")"
  before="$(trim "$before")"
  after="$(trim "$after")"
  name="${surface:-row $rows}"

  after_url="$(first_url "$after")"
  before_url="$(first_url "$before")"
  if [[ -z "$surface" ]]; then
    problems+="  - Row $rows doesn't name its surface."$'\n'
  fi
  if [[ -z "$after_url" ]]; then
    problems+="  - $name: After has no screenshot uploaded to GitHub."$'\n'
  elif [[ -n "$before_url" ]]; then
    if [[ "$before_url" == "$after_url" ]]; then
      problems+="  - $name: Before and After are the same image."$'\n'
    else
      shown+="  $name: before and after"$'\n'
    fi
  elif [[ "$(plain "$before")" =~ ^new([^[:alnum:]].*)?$ ]]; then
    shown+="  $name: new, after"$'\n'
  else
    problems+="  - $name: Before has no screenshot uploaded to GitHub, and doesn't say new."$'\n'
  fi
done <<<"$visible"

if [[ -n "$shown" && -z "$problems" ]]; then
  printf 'Screenshots:\n%s' "$shown"
  exit 0
fi
if ((tables > 0 && rows == 0)) && [[ -z "$problems" ]]; then
  problems='  - The | Surface | Before | After | table has no rows.'$'\n'
fi
if ((tables == 0)) && [[ -z "$problems" ]]; then
  problems='  - The description has no | Surface | Before | After | table and no Visual-exempt: line.'$'\n'
fi

if [[ "${GITHUB_ACTIONS-}" == true ]]; then
  echo "::error title=No before and after screenshots::This pull request changes the app's UI. Add a Before and After table to the description, or a Visual-exempt: line."
fi
problems="${problems%$'\n'}"
ui_list="$(sed -n '1,10s/^/  /p' <<<"$ui")"
count="$(wc -l <<<"$ui" | tr -d ' ')"
if ((count > 10)); then ui_list+=$'\n'"  and $((count - 10)) more"; fi
cat >&2 <<MSG
This pull request changes the app's UI:
$ui_list
but its description doesn't show the change:
$problems

Add one of these to the description, outside HTML comments and code
blocks:

1. A table with a screenshot of each surface you changed:

   | Surface | Before | After |
   | --- | --- | --- |
   | Settings · Autonomy | ![before](./before.png) | ![after](./after.png) |

   On github.com, drag each PNG into its cell. From a shell, write the
   table into body.md and run
   gh pr edit <number> --body-file body.md --attach before.png --attach after.png
   which uploads the files and points the references at them.
   Write new under Before for a surface that didn't exist.

2. A line that says why nothing visible changed, at least 10 characters:

   Visual-exempt: moves the Viewer's hit testing into a helper, no pixels change

Editing the description runs this check again.
MSG
exit 1
