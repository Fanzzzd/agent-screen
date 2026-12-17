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

exit "$failed"
