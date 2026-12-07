#!/usr/bin/env bash
# Tests check-changeset.sh on pull request descriptions and changed paths
# shaped like real ones, including ways around the check.
set -euo pipefail

check="$(cd "$(dirname "$0")" && pwd)/check-changeset.sh"
unset GITHUB_ACTIONS

failed=0
expect() { # <name> <pass|fail> <body> <changed paths, one per line>
  local got=pass
  PR_BODY="$3" "$check" <<<"$4" >/dev/null 2>&1 || got=fail
  if [[ "$got" == "$2" ]]; then
    echo "ok   $1"
  else
    echo "FAIL $1: want $2, got $got"
    failed=1
  fi
}

template="$(cat "$(dirname "$check")/../PULL_REQUEST_TEMPLATE.md")"
checked="${template/'- [ ] Not needed'/- [x] Not needed}"
app='apps/macos/src/control/debug.rs'

# What needs no changeset.
expect "no file changed" pass "" ""
expect "docs, tests and CI" pass "" "docs/DEVELOPMENT.md
tests/e2e/src/bin/robust.rs
.github/workflows/ci.yml
apps/macos/scripts/bundle.sh
apps/macos/tests/smoke.rs
crates/model/tests/placement.rs
apps/website/src/index.ts"
expect "a crate that doesn't ship" pass "" "crates/colorsync/src/main.rs"

# Each shipped source root needs one.
for path in apps/macos/src/core.rs apps/macos/resources/Info.plist \
  crates/mcp/src/tools.rs crates/model/src/placement.rs \
  crates/store/src/lib.rs crates/mcp/resources/tools.json; do
  expect "$path without a changeset" fail "" "$path"
done

# A changeset.
expect "a changeset" pass "" "$app
.changeset/keep-window.md"
expect "only the changeset README" fail "" "$app
.changeset/README.md"
expect "a changeset in a subfolder" fail "" "$app
.changeset/drafts/keep-window.md"
expect "a changeset that isn't markdown" fail "" "$app
.changeset/keep-window.txt"
expect "a changeset's old path after a rename" pass "" "$app
.changeset/keep-window-2.md
.changeset/keep-window.md"

# Not needed.
expect "the untouched template" fail "$template" "$app"
expect "Not needed checked" pass "$checked" "$app"
expect "Not needed checked with X" pass "${template/'- [ ] Not needed'/- [X] Not needed}" "$app"
expect "Not needed checked, CRLF" pass "${checked//$'\n'/$'\r\n'}" "$app"
expect "Not needed checked with *" pass "* [x] Not needed: users won't notice this change" "$app"
expect "Not needed checked, indented" pass "  - [x] Not needed" "$app"
expect "Added checked, no file" fail "${template/'- [ ] Added'/- [x] Added}" "$app"
expect "Not needed in an HTML comment" fail "<!-- - [x] Not needed -->" "$app"
expect "Not needed after an unclosed comment" fail "<!--
- [x] Not needed" "$app"
expect "Not needed in a code block" fail "\`\`\`
- [x] Not needed
\`\`\`" "$app"
expect "Not needed mid-line" fail "I think - [x] Not needed" "$app"
expect "Not needed with no box" fail "- Not needed" "$app"
expect "no description" fail "" "$app"

# Rename origins: pr-evidence.yml passes the old path of a renamed file.
expect "app file moved out of src/" fail "" "apps/macos/legacy/debug.rs
$app"

exit "$failed"
