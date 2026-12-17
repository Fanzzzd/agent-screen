#!/usr/bin/env bash
# Self-tests for check-lint-ratchet.py on synthetic Clippy output.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
check="$here/check-lint-ratchet.py"
unset GITHUB_ACTIONS

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

failed=0

expect() { # <name> <pass|fail> <cmd...>
  local name="$1" want="$2"
  shift 2
  local got=pass
  "$@" >/dev/null 2>&1 || got=fail
  if [[ "$got" == "$want" ]]; then
    echo "ok   $name"
  else
    echo "FAIL $name: want $want, got $got"
    failed=1
  fi
}

diag() { # <lint> <path> <line>
  printf '{"reason":"compiler-message","message":{"code":{"code":"%s"},"level":"warning","message":"m","spans":[{"is_primary":true,"file_name":"%s","line_start":%s,"column_start":1}]}}\n' "$1" "$2" "$3"
}

run() { "$check" --root "$tmp" --ratchet "$tmp/r.txt" --diagnostics "$tmp/d.json" "$@"; }

# Two warnings in a.rs, one repeated by the test target (counted once).
{ diag clippy::unwrap_used src/a.rs 1; diag clippy::unwrap_used src/a.rs 2; diag clippy::unwrap_used src/a.rs 2; diag clippy::exit vendor/x/src/v.rs 1; } > "$tmp/d.json"
printf '2 clippy::unwrap_used src/a.rs\n' > "$tmp/r.txt"
expect "counts at budget pass; duplicates and vendor/ ignored" pass run

{ diag clippy::unwrap_used src/a.rs 1; diag clippy::unwrap_used src/a.rs 2; diag clippy::unwrap_used src/a.rs 3; } > "$tmp/d.json"
expect "count above budget fails" fail run

diag clippy::unwrap_used src/b.rs 1 > "$tmp/d.json"
printf '2 clippy::unwrap_used src/a.rs\n' > "$tmp/r.txt"
expect "warning in an unlisted file fails" fail run

diag clippy::unwrap_used src/a.rs 1 > "$tmp/d.json"
expect "count below budget fails until tightened" fail run
expect "--tighten locks in the lower count" pass run --tighten
grep -q '^1 clippy::unwrap_used src/a.rs$' "$tmp/r.txt" || { echo "FAIL tighten wrote $(cat "$tmp/r.txt")"; failed=1; }

: > "$tmp/d.json"
expect "--tighten drops a cleaned file" pass run --tighten
if grep -q 'src/a.rs' "$tmp/r.txt"; then echo "FAIL cleaned entry kept"; failed=1; fi

printf '1 clippy::unwrap_used src/a.rs\n' > "$tmp/base.txt"
printf '2 clippy::unwrap_used src/a.rs\n' > "$tmp/r.txt"
{ diag clippy::unwrap_used src/a.rs 1; diag clippy::unwrap_used src/a.rs 2; } > "$tmp/d.json"
expect "raising a budget against the base fails" fail run --base-ratchet "$tmp/base.txt"

printf '1 clippy::unwrap_used src/a.rs\n1 clippy::unwrap_used src/b.rs\n' > "$tmp/r.txt"
{ diag clippy::unwrap_used src/a.rs 1; diag clippy::unwrap_used src/b.rs 1; } > "$tmp/d.json"
expect "adding a file for a ratcheted lint fails against the base" fail run --base-ratchet "$tmp/base.txt"

printf '1 clippy::unwrap_used src/a.rs\n3 clippy::use_self src/b.rs\n' > "$tmp/r.txt"
{ diag clippy::unwrap_used src/a.rs 1; for i in 1 2 3; do diag clippy::use_self src/b.rs "$i"; done; } > "$tmp/d.json"
expect "a lint new to the ratchet may bring its entries" pass run --base-ratchet "$tmp/base.txt"

printf '2 clippy::unwrap_used src/a.rs\n' > "$tmp/r.txt"
expect "--base-only skips Clippy and catches a raise" fail run --base-ratchet "$tmp/base.txt" --base-only
printf '1 clippy::unwrap_used src/a.rs\n' > "$tmp/r.txt"
expect "--base-only passes an unchanged ratchet" pass "$check" --ratchet "$tmp/r.txt" --base-ratchet "$tmp/base.txt" --base-only

printf 'two clippy::unwrap_used src/a.rs\n' > "$tmp/r.txt"
expect "malformed ratchet line fails" fail run

printf '{"reason":"compiler-message","message":{"code":{"code":"clippy::float_cmp"},"level":"warning","message":"m","spans":[{"is_primary":true,"file_name":"/rust/core/src/macros/mod.rs","line_start":46,"column_start":1,"expansion":{"span":{"file_name":"src/m.rs","line_start":12,"column_start":5}}}]}}\n' > "$tmp/d.json"
printf '1 clippy::float_cmp src/m.rs\n' > "$tmp/r.txt"
expect "macro-expanded warning attributes to call-site file" pass run
: > "$tmp/r.txt"
expect "macro-expanded warning in unlisted file fails" fail run

exit "$failed"
