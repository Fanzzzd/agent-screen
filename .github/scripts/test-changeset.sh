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
tests/linux-e2e/run_e2e.py
fuzz/fuzz_targets/control.rs
.github/workflows/ci.yml
apps/macos/scripts/bundle.sh
apps/macos/tests/smoke.rs
apps/linux/tests/smoke.rs
apps/windows/scripts/package-beta.ps1
apps/windows/tests/smoke.rs
crates/model/tests/placement.rs
crates/ui/tests/smoke.rs
apps/website/src/index.ts"
expect "a crate that doesn't ship" pass "" "crates/tools/src/main.rs"

# Each shipped source root needs one.
for path in \
  apps/macos/src/core.rs apps/macos/resources/Info.plist apps/macos/assets/app-icon.png apps/macos/native/Playback.m \
  apps/linux/src/main.rs apps/linux/src/ui/viewer.rs apps/linux/resources/agent-screen.desktop apps/linux/assets/icon.png \
  apps/windows/src/main.rs apps/windows/src/ui/app.rs apps/windows/resources/app.manifest apps/windows/assets/icon.ico \
  crates/mcp/src/tools.rs crates/mcp/resources/tools.json \
  crates/model/src/placement.rs \
  crates/store/src/lib.rs \
  crates/ui/src/button.rs crates/ui/assets/icons/pointer.svg \
  crates/colorsync/src/main.rs; do
  expect "$path without a changeset" fail "" "$path"
done

for path in apps/macos/native/Playback.m apps/linux/src/main.rs apps/windows/src/main.rs crates/ui/src/button.rs crates/colorsync/src/main.rs; do
  expect "$path with a changeset" pass "" "$path
.changeset/cross-platform.md"
  expect "$path with Not needed checked" pass "$checked" "$path"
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

# File status from the GitHub API: status, path and old path, tab-separated.
t=$'\t'
expect "an added changeset" pass "" "modified${t}$app${t}
added${t}.changeset/keep-window.md${t}"
expect "a deleted changeset" fail "" "modified${t}$app${t}
removed${t}.changeset/keep-window.md${t}"
expect "a changeset renamed out of .changeset/" fail "" "modified${t}$app${t}
renamed${t}docs/keep-window.md${t}.changeset/keep-window.md"
expect "a changeset renamed into .changeset/" pass "" "modified${t}$app${t}
renamed${t}.changeset/keep-window.md${t}docs/keep-window.md"
expect "a changeset renamed within .changeset/" pass "" "modified${t}$app${t}
renamed${t}.changeset/keep-window-2.md${t}.changeset/keep-window.md"
expect "the README renamed into .changeset/" fail "" "modified${t}$app${t}
renamed${t}.changeset/README.md${t}docs/README.md"
expect "a deleted app file" fail "" "removed${t}$app${t}"
expect "an app file renamed out of src/" fail "" "renamed${t}apps/macos/legacy/debug.rs${t}$app"
expect "an app file renamed into src/" fail "" "renamed${t}$app${t}apps/macos/legacy/debug.rs"
expect "a deleted app file, an added changeset" pass "" "removed${t}$app${t}
added${t}.changeset/drop-debug.md${t}"
expect "a doc renamed, no app file" pass "" "renamed${t}docs/b.md${t}docs/a.md"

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
expect "Not needed after <!-- in a fence" pass "\`\`\`html
<!-- an example
\`\`\`
- [x] Not needed" "$app"
expect "Not needed after a shorter fence in a fence" fail "\`\`\`\`
\`\`\`
- [x] Not needed
\`\`\`\`" "$app"
expect "Not needed after a tilde line in a backtick fence" fail "\`\`\`
~~~
- [x] Not needed
\`\`\`" "$app"
expect "Not needed after <!-- in an inline code span" pass "Write \`<!--\` to hide a note.
- [x] Not needed" "$app"
expect "Not needed in an indented code block" fail "Example:

    - [x] Not needed" "$app"
expect "Not needed in a tab-indented code block" fail "$(printf '\t- [x] Not needed')" "$app"
expect "Not needed nested in a list" pass "- Changeset

    - [x] Not needed" "$app"
expect "Not needed in a code block nested in a list" fail "- Notes

      - [x] Not needed" "$app"
expect "Not needed after a code block nested in a list" pass "- Notes

      code
    - [x] Not needed" "$app"
expect "Not needed in a list nested 2 deep" pass "- Notes

  - [x] Not needed" "$app"
expect "Not needed mid-line" fail "I think - [x] Not needed" "$app"
expect "Not needed with no box" fail "- Not needed" "$app"
expect "no description" fail "" "$app"

# Rename origins: pr-evidence.yml passes the old path of a renamed file.
expect "app file moved out of src/" fail "" "apps/macos/legacy/debug.rs
$app"

exit "$failed"
