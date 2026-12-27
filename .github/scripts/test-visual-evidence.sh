#!/usr/bin/env bash
# Tests check-visual-evidence.sh on pull request descriptions and changed
# paths shaped like real ones, including ways around the check.
set -euo pipefail

check="$(cd "$(dirname "$0")" && pwd)/check-visual-evidence.sh"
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

a='https://github.com/user-attachments/assets/0f3c1b2e-1111-4a5b-9c8d-aaaaaaaaaaaa'
b='https://github.com/user-attachments/assets/7d2e4f6a-2222-4b6c-8d9e-bbbbbbbbbbbb'
old='https://user-images.githubusercontent.com/12345/200000000-abcdef.png'
priv='https://private-user-images.githubusercontent.com/12345/300000000-abcdef.png?jwt=eyJ0eXAi.x.y'
ui='apps/macos/src/ui/settings.rs'
macos_asset='apps/macos/assets/status/idle.svg'
macos_icon_json='apps/macos/resources/AppIcon.icon/icon.json'
macos_icon_png='apps/macos/resources/AppIcon.icon/Assets/pointer.png'
macos_icns='apps/macos/resources/AppIcon.icns'
macos_assets_car='apps/macos/resources/Assets.car'
linux_ui='apps/linux/src/ui/viewer.rs'
linux_asset='apps/linux/assets/icon.png'
windows_ui='apps/windows/src/ui/app.rs'
windows_asset='apps/windows/assets/icon.ico'
shared_ui='crates/ui/src/button.rs'
asset='crates/ui/assets/icons/pointer.svg'
other='apps/macos/src/control/debug.rs
apps/macos/resources/Info.plist
apps/macos/resources/scrcpy-LICENSE.txt
apps/linux/src/control/mod.rs
apps/linux/src/core/mod.rs
apps/linux/src/web/http.rs
apps/windows/src/control/mod.rs
apps/windows/src/win/mod.rs
apps/windows/scripts/package-beta.ps1
crates/model/src/placement.rs
docs/DEVELOPMENT.md'

table() { # <before> <after>
  printf '## Screenshots\n\n<!-- visual:begin -->\n| Surface | Before | After |\n| --- | --- | --- |\n| Settings · Autonomy | %s | %s |\n<!-- visual:end -->\n' "$1" "$2"
}

bare_table() { # <before> <after>, with no comments of its own
  printf '| Surface | Before | After |\n| --- | --- | --- |\n| Viewer | %s | %s |\n' "$1" "$2"
}

# What needs no screenshots.
expect "no UI file changed" pass "" "$other"
expect "no file changed" pass "" ""
expect "a UI-looking path elsewhere" pass "" "apps/website/src/ui/page.tsx
apps/macos/src/uikit.rs
apps/macos/resources/AppIcon.icns.bak
apps/macos/resources/Info.plist
apps/linux/src/uikit.rs
apps/windows/src/uikit.rs
docs/apps/macos/src/ui/x.md
docs/apps/linux/src/ui/x.md
docs/apps/windows/src/ui/x.md"

# Each UI and asset root requires screenshots or Visual-exempt.
for path in "$ui" "$macos_asset" "$macos_icon_json" "$macos_icon_png" \
  "$macos_icns" "$macos_assets_car" "$linux_ui" "$linux_asset" \
  "$windows_ui" "$windows_asset" "$shared_ui" "$asset"; do
  expect "$path without screenshots" fail "" "$path"
  expect "$path with screenshots" pass "$(table "![b]($a)" "![a]($b)")" "$path"
  expect "$path with Visual-exempt" pass "Visual-exempt: refactors layout helpers without changing rendered pixels" "$path"
done

# Before and After.
expect "markdown images" pass "$(table "![before]($a)" "![after]($b)")" "$ui"
expect "img tags" pass "$(table "<img width=\"400\" alt=\"before\" src=\"$a\" />" "<img width=\"400\" alt=\"after\" src=\"$b\" />")" "$ui"
expect "bare attachment links" pass "$(table "$a" "$b")" "$ui"
expect "older user-images hosts" pass "$(table "![b]($old)" "![a]($priv)")" "$ui"
expect "an asset changed" pass "$(table "![b]($a)" "![a]($b)")" "$asset"
expect "a shared UI kit file changed without screenshots" fail "" "$shared_ui"
expect "a shared UI kit file changed with screenshots" pass "$(table "![b]($a)" "![a]($b)")" "$shared_ui"
expect "CRLF line endings from the web editor" pass "$(table "![b]($a)" "![a]($b)" | sed 's/$/\r/')" "$ui"
expect "table without outer pipes" pass "$(printf 'Surface | Before | After\n--- | --- | ---\nViewer | ![b](%s) | ![a](%s)\n' "$a" "$b")" "$ui"
expect "aligned delimiter row and case" pass "$(printf '| surface | BEFORE | after |\n|:---|:---:|---:|\n| Viewer | ![b](%s) | ![a](%s) |\n' "$a" "$b")" "$ui"
expect "two good rows" pass "$(printf '| Surface | Before | After |\n| --- | --- | --- |\n| Viewer | ![b](%s) | ![a](%s) |\n| Peek | new | ![a](%s) |\n' "$a" "$b" "$a")" "$ui"
expect "a good row, then an incomplete one" fail "$(printf '| Surface | Before | After |\n| --- | --- | --- |\n| Viewer | ![b](%s) | ![a](%s) |\n| Peek | | |\n' "$a" "$b")" "$ui"
expect "an incomplete row, then a good one" fail "$(printf '| Surface | Before | After |\n| --- | --- | --- |\n| Viewer | | |\n| Peek | ![b](%s) | ![a](%s) |\n' "$a" "$b")" "$ui"
expect "a good row with an empty Surface" fail "$(printf '| Surface | Before | After |\n| --- | --- | --- |\n|  | ![b](%s) | ![a](%s) |\n' "$a" "$b")" "$ui"
expect "a Surface of only markup" fail "$(printf '| Surface | Before | After |\n| --- | --- | --- |\n| ** | ![b](%s) | ![a](%s) |\n' "$a" "$b")" "$ui"
expect "a table with no rows" fail "$(printf '| Surface | Before | After |\n| --- | --- | --- |\n')" "$ui"
expect "a second table with a bad row" fail "$(table "![b]($a)" "![a]($b)")

$(bare_table "![b]($a)" '')" "$ui"

# A new surface.
expect "Before says new" pass "$(table new "![a]($b)")" "$ui"
expect "Before says \`New\`" pass "$(table "\`New\`" "![a]($b)")" "$ui"
expect "Before says new (first version)" pass "$(table 'new (first version)' "![a]($b)")" "$ui"
expect "Before says renewed" fail "$(table renewed "![a]($b)")" "$ui"
expect "Before says not new" fail "$(table 'not new' "![a]($b)")" "$ui"
expect "Before empty" fail "$(table '' "![a]($b)")" "$ui"
expect "After says new" fail "$(table "![b]($a)" new)" "$ui"

# Screenshots that don't count.
expect "the same image twice" fail "$(table "![b]($a)" "![a]($a)")" "$ui"
expect "the same image, different queries" fail "$(table "![b]($a?a=1)" "![a]($a?a=2)")" "$ui"
expect "the same image, query on one side" fail "$(table "![b]($a)" "![a]($a?raw=true)")" "$ui"
expect "the same image, different fragments" fail "$(table "![b]($a#before)" "![a]($a#after)")" "$ui"
expect "the same private image, different tokens" fail "$(table "![b]($priv)" "![a](${priv%%\?*}?jwt=other)")" "$ui"
expect "After empty" fail "$(table "![b]($a)" '')" "$ui"
expect "images hosted elsewhere" fail "$(table '![b](https://example.com/b.png)' '![a](https://example.com/a.png)')" "$ui"
expect "a lookalike host" fail "$(table '![b](https://github.com.evil.example/user-attachments/assets/1)' '![a](https://evil.example/github.com/user-attachments/assets/2)')" "$ui"
expect "local paths never uploaded" fail "$(table '![b](./before.png)' '![a](./after.png)')" "$ui"
expect "an image only under Surface" fail "$(printf '| Surface | Before | After |\n| --- | --- | --- |\n| ![a](%s) | | |\n' "$b")" "$ui"
expect "no delimiter row" fail "$(printf '| Surface | Before | After |\n| Viewer | ![b](%s) | ![a](%s) |\n' "$a" "$b")" "$ui"
expect "rows after a break don't belong" fail "$(printf '| Surface | Before | After |\n| --- | --- | --- |\n\n| Viewer | ![b](%s) | ![a](%s) |\n' "$a" "$b")" "$ui"
expect "other column headers" fail "$(printf '| Surface | Old | New |\n| --- | --- | --- |\n| Viewer | ![b](%s) | ![a](%s) |\n' "$a" "$b")" "$ui"
expect "an attachment URL with only a query" fail "$(table '![b](https://github.com/user-attachments/assets/?x=1)' '![a](https://github.com/user-attachments/assets/?x=2)')" "$ui"
expect "an attachment URL with only a fragment" fail "$(table '![b](https://github.com/user-attachments/assets/#b)' '![a](https://user-images.githubusercontent.com/#a)')" "$ui"
expect "a surface of empty HTML tags" fail "$(printf '| Surface | Before | After |\n| --- | --- | --- |\n| <span></span> | ![b](%s) | ![a](%s) |\n' "$a" "$b")" "$ui"
expect "a delimiter row of 2 cells" fail "$(printf '| Surface | Before | After |\n| --- | --- |\n| Viewer | ![b](%s) | ![a](%s) |\n' "$a" "$b")" "$ui"
expect "a delimiter row of 4 cells" fail "$(printf '| Surface | Before | After |\n| --- | --- | --- | --- |\n| Viewer | ![b](%s) | ![a](%s) |\n' "$a" "$b")" "$ui"
expect "a line with no pipe is still a row" fail "$(bare_table "![b]($a)" "![a]($b)")
Peek without screenshots" "$ui"
expect "a heading ends the table" pass "$(bare_table "![b]($a)" "![a]($b)")
## Notes" "$ui"

# Hidden from the rendered description.
expect "the untouched template" fail "$(cat "$(dirname "$check")/../PULL_REQUEST_TEMPLATE.md")" "$ui"
expect "table inside an HTML comment" fail "<!--
$(bare_table "![b]($a)" "![a]($b)")
-->" "$ui"
expect "table after an unclosed comment" fail "<!-- note
$(bare_table "![b]($a)" "![a]($b)")" "$ui"
expect "table in a code block" fail "\`\`\`markdown
$(table "![b]($a)" "![a]($b)")
\`\`\`" "$ui"
expect "URL only inside a comment in the cell" fail "$(table "<!-- $a -->" "<!-- ![a]($b) -->")" "$ui"
expect "exempt line inside a comment" fail "<!-- Visual-exempt: renames a private helper, no pixels change -->" "$ui"
expect "exempt line in a code block" fail "~~~
Visual-exempt: renames a private helper, no pixels change
~~~" "$ui"
expect "a comment ends at its first -->" pass "<!-- note
$(table "![b]($a)" "![a]($b)")" "$ui"
expect "<!-- inside a fence hides nothing below" pass "\`\`\`html
<!-- an example comment
\`\`\`
$(table "![b]($a)" "![a]($b)")" "$ui"
expect "a shorter fence doesn't close a longer one" fail "\`\`\`\`markdown
\`\`\`
$(bare_table "![b]($a)" "![a]($b)")
\`\`\`\`" "$ui"
expect "a tilde line doesn't close a backtick fence" fail "\`\`\`
~~~
$(bare_table "![b]($a)" "![a]($b)")
\`\`\`" "$ui"
expect "a closing fence with text after doesn't close" fail "~~~
~~~ not a close
$(bare_table "![b]($a)" "![a]($b)")
~~~" "$ui"
expect "a longer closing fence closes" pass "\`\`\`
x
\`\`\`\`\`
$(bare_table "![b]($a)" "![a]($b)")" "$ui"
expect "a fence indented 4 spaces is no fence" pass "    \`\`\`
$(bare_table "![b]($a)" "![a]($b)")" "$ui"
expect "backticks in the info string are no fence" pass "\`\`\` a\`b
$(bare_table "![b]($a)" "![a]($b)")" "$ui"
expect "a fence inside a comment opens nothing" pass "<!--
\`\`\`
-->
$(bare_table "![b]($a)" "![a]($b)")" "$ui"
expect "a closed comment hides only itself" pass "<!-- note -->
$(table "![b]($a)" "![a]($b)")" "$ui"
expect "<!-- in an inline code span hides nothing below" pass "Write \`<!--\` to hide a note.
$(bare_table "![b]($a)" "![a]($b)")" "$ui"
expect "<!-- in a double-backtick span hides nothing" pass "Use \`\`a <!-- b\`\` here.
$(bare_table "![b]($a)" "![a]($b)")" "$ui"
expect "an unmatched backtick doesn't shield <!--" fail "A \` then <!-- note
$(bare_table "![b]($a)" "![a]($b)")" "$ui"
expect "table in an indented code block" fail "Example:

$(bare_table "![b]($a)" "![a]($b)" | sed 's/^/    /')" "$ui"
expect "exempt line in an indented code block" fail "Example:

    Visual-exempt: renames a private helper, no pixels change" "$ui"
expect "exempt line after a tab" fail "$(printf '\tVisual-exempt: renames a private helper, no pixels change')" "$ui"

# Visual-exempt.
expect "exempt with a reason" pass "Visual-exempt: renames a private helper, no pixels change" "$ui"
expect "exempt, exactly 10 characters" pass "Visual-exempt: 0123456789" "$ui"
expect "exempt, 9 characters" fail "Visual-exempt: 012345678" "$ui"
expect "exempt, padded to 10 with spaces" fail "Visual-exempt: 012345678          " "$ui"
expect "exempt with no reason" fail "Visual-exempt:" "$ui"
expect "exempt without a space" fail "Visual-exempt:renames a private helper" "$ui"
expect "exempt mid-line" fail "See Visual-exempt: renames a private helper, no pixels change" "$ui"
expect "exempt among other text" pass "## What and why

Splits the Viewer's hit testing into a helper.

Visual-exempt: hit testing moved, the Viewer draws the same pixels
" "$ui"
expect "no description" fail "" "$ui"

# Rename origins: pr-evidence.yml passes the old path of a renamed file.
expect "a UI file moved out of ui/" fail "" "apps/macos/src/viewer.rs
apps/macos/src/ui/viewer.rs"
expect "a UI file moved out of ui/, with screenshots" pass "$(table "![b]($a)" "![a]($b)")" "apps/macos/src/viewer.rs
apps/macos/src/ui/viewer.rs"
expect "a Linux UI file moved out of ui/" fail "" "apps/linux/src/viewer.rs
apps/linux/src/ui/viewer.rs"
expect "a Windows UI file moved out of ui/" fail "" "apps/windows/src/app.rs
apps/windows/src/ui/app.rs"

exit "$failed"
