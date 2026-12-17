#!/usr/bin/env bash
# Self-tests for check-docs-links.py on synthetic repositories.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
check="$here/check-docs-links.py"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

failed=0

expect() { # <name> <pass|fail> <repo>
  local name="$1" want="$2" got=pass
  "$check" "$3" >/dev/null 2>&1 || got=fail
  if [[ "$got" == "$want" ]]; then
    echo "ok   $name"
  else
    echo "FAIL $name: want $want, got $got"
    failed=1
  fi
}

repo() { # <name>: a clean repository with one good link of each kind
  local dir="$tmp/$1"
  mkdir -p "$dir/docs" "$dir/apps/website/public" "$dir/vendor/x"
  printf '# Readme\n[guide](docs/guide.md) [top](#top) [site](https://example.com)\n![logo](docs/)\n[ref]: docs/guide.md\n' > "$dir/README.md"
  printf '# Guide\n[back](../README.md#readme)\n' > "$dir/docs/guide.md"
  printf '[dead](missing.md)\n' > "$dir/vendor/x/README.md"
  printf '[dead](missing.md)\n' > "$dir/CHANGELOG.md"
  printf '<a href="https://github.com/o/r/blob/main/ARCHITECTURE.md">a</a>\n' > "$dir/apps/website/public/index.html"
  echo "$dir"
}

expect "a clean repository" pass "$(repo clean)"

dir="$(repo adr)"
mkdir -p "$dir/docs/adr"
expect "a docs/adr directory" fail "$dir"

dir="$(repo dead)"
printf '[gone](docs/gone.md)\n' >> "$dir/docs/guide.md"
expect "a dead relative link" fail "$dir"

dir="$(repo deadref)"
printf '\n[gone]: ./nowhere/\n' >> "$dir/README.md"
expect "a dead reference link" fail "$dir"

dir="$(repo code)"
printf '```\n[x](fenced.md)\n```\nInline `[x](inline.md)` is code.\n' >> "$dir/docs/guide.md"
expect "links in code are skipped" pass "$dir"

dir="$(repo web)"
printf 'See https://github.com/o/r/tree/main/docs/adr\n' > "$dir/apps/website/public/llms.txt"
expect "a website link into docs/adr" fail "$dir"

dir="$(repo tilde)"
printf '~~~~\n~~~\n[x](inner.md)\n~~~~\n' >> "$dir/docs/guide.md"
expect "a 4-tilde fence with an inner 3-tilde line" pass "$dir"
printf '[gone](after.md)\n' >> "$dir/docs/guide.md"
expect "a dead link after a 4-tilde fence" fail "$dir"

dir="$(repo parens)"
mkdir -p "$dir/docs" && : > "$dir/docs/foo(bar).md"
printf '[x](docs/foo(bar).md)\n' >> "$dir/README.md"
expect "balanced parentheses in a destination" pass "$dir"
printf '[x](docs/foo(baz).md)\n' >> "$dir/README.md"
expect "a dead link with balanced parentheses" fail "$dir"

dir="$(repo angle)"
printf '[x](<missing file.md>)\n' >> "$dir/README.md"
expect "a dead angle-bracket link" fail "$dir"

dir="$(repo title)"
printf "[x](missing.md 'title')\n" >> "$dir/README.md"
expect "a dead link with a single-quoted title" fail "$dir"

dir="$(repo esctitle)"
printf '[x](missing.md "say \\"hello\\"")\n' >> "$dir/README.md"
expect "a dead link with escaped quotes in a title" fail "$dir"

dir="$(repo dblcode)"
printf 'Inline ``a ` [x](fake.md)`` is code.\n' >> "$dir/docs/guide.md"
expect "double-backtick code with a single backtick" pass "$dir"

dir="$(repo spacelink)"
printf '[x](missing file.md)\n' >> "$dir/README.md"
expect "a space in a bare destination is not a link" pass "$dir"

dir="$(repo unicode)"
printf '[gone](missing.md)\n' > "$dir/docs/中文.md"
(cd "$dir" && git init -q && git add -A)
expect "a dead link in a non-ASCII filename" fail "$dir"

dir="$(repo adrhref)"
printf '<a href="/docs/adr">a</a>\n' > "$dir/apps/website/public/a.html"
expect "an href to /docs/adr" fail "$dir"
printf '<a href="/docs/adr#section">a</a>\n' > "$dir/apps/website/public/a.html"
expect "an href to /docs/adr#section" fail "$dir"

exit "$failed"
