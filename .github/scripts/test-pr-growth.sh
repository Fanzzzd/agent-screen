#!/usr/bin/env bash
# Tests check-pr-growth.sh on changed files and descriptions.
set -euo pipefail

check="$(cd "$(dirname "$0")" && pwd)/check-pr-growth.sh"
unset GITHUB_ACTIONS

failed=0
expect() { # <name> <pass|fail> <body> <numstat>
  local got=pass
  PR_BODY="$3" "$check" < <(printf '%b\n' "$4") >/dev/null 2>&1 || got=fail
  if [[ "$got" == "$2" ]]; then
    echo "ok   $1"
  else
    echo "FAIL $1: want $2, got $got"
    failed=1
  fi
}

big='1001\t0\tapps/macos/src/a.rs'
why='Growth: end_transaction cannot carry this, since phones have no window to return.'

expect "at the limit" pass "" '1000\t0\tapps/macos/src/a.rs'
expect "one over the limit" fail "" "$big"
expect "removed lines count against added ones" pass "" "$big\n0\t1\tcrates/model/src/b.rs"
expect "tests count too" fail "" '600\t0\tcrates/model/src/a.rs\n600\t0\tcrates/model/src/a/tests.rs'
expect "vendored code, docs and pictures don't count" pass "" \
  '9000\t0\tvendor/gpui/src/a.rs\n9000\t0\tdocs/a.md\n-\t-\tapps/macos/assets/a.png'
expect "over the limit with a reason" pass "$why" "$big"
expect "a short reason" fail "Growth: new feature" "$big"
expect "a reason in a comment" fail "<!-- $why -->" "$big"
expect "no files" pass "" ""

exit "$failed"
