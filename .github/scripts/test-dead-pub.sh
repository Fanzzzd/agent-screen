#!/usr/bin/env bash
# Self-tests for check-dead-pub.py on a synthetic repository.
set -euo pipefail

check="$(cd "$(dirname "$0")" && pwd)/check-dead-pub.py"
unset GITHUB_ACTIONS
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/crates/a/src" "$tmp/tests/e2e/src"

failed=0
expect() { # <name> <pass|fail> <lib.rs> [e2e.rs]
  printf '%b\n' "$3" > "$tmp/crates/a/src/lib.rs"
  printf '%b\n' "${4-}" > "$tmp/tests/e2e/src/main.rs"
  local got=pass
  "$check" --root "$tmp" >/dev/null 2>&1 || got=fail
  if [[ "$got" == "$2" ]]; then
    echo "ok   $1"
  else
    echo "FAIL $1: want $2, got $got"
    failed=1
  fi
}

unit='\n#[cfg(test)]\nmod tests {\n    fn t() { lone(); }\n}'
expect "an item other code calls" pass 'pub fn lone() {}\nfn main() { lone(); }'
expect "an item nothing names" fail 'pub fn lone() {}'
expect "an item only its unit test calls" fail "pub fn lone() {}$unit"
expect "an item code after the unit tests calls" pass "pub fn lone() {}$unit\nfn main() { lone(); }"
expect "an item only a comment names" fail '/// See `lone`.\npub const fn lone() {}'
expect "an item an e2e script calls" pass 'pub fn lone() {}' 'fn main() { a::lone(); }'
expect "a private item, which rustc reports" pass 'fn lone() {}'

exit "$failed"
