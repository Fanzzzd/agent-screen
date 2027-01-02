#!/usr/bin/env bash
# Tests check-versions.sh on a copy of the files it reads.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
failed=0
expect() { # <name> <pass|fail> [file to put at 0.0.1, line pattern before its version]
  rm -rf "$tmp/repo"
  mkdir "$tmp/repo"
  (cd "$root" && tar -cf - knope.toml Cargo.lock apps/*/Cargo.toml crates/*/Cargo.toml) | tar -xf - -C "$tmp/repo"
  if [[ -n "${3:-}" ]]; then
    awk -v name="$4" '$0 == name { found = 1 } found && /^version = / { $0 = "version = \"0.0.1\""; found = 0 } { print }' \
      "$root/$3" >"$tmp/repo/$3"
  fi
  local got=pass
  "$root/.github/scripts/check-versions.sh" "$tmp/repo" >/dev/null 2>&1 || got=fail
  if [[ "$got" == "$2" ]]; then echo "ok   $1"; else echo "FAIL $1: want $2, got $got"; failed=1; fi
}
expect "the repository's own versions agree" pass
for app in linux windows; do
  expect "apps/$app left behind" fail "apps/$app/Cargo.toml" "name = \"agent-screen-$app\""
  expect "$app left behind in Cargo.lock" fail Cargo.lock "name = \"agent-screen-$app\""
done
expect "a package knope doesn't version" pass crates/store/Cargo.toml 'name = "agent-screen-store"'
exit "$failed"
