#!/usr/bin/env bash
# Self-tests for check-file-lines.py on synthetic repositories.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
check="$here/check-file-lines.py"
unset GITHUB_ACTIONS

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

failed=0

make_lines() { # <path> <count>
  mkdir -p "$(dirname "$1")"
  awk -v n="$2" 'BEGIN { for (i = 1; i <= n; i++) printf "// line %d\n", i }' > "$1"
}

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

# 1. Clean repo under limit passes.
r1="$tmp/r1"
make_lines "$r1/crates/model/src/a.rs" 800
make_lines "$r1/apps/macos/native/Bridge.m" 120
make_lines "$r1/apps/website/public/styles.css" 1200
make_lines "$r1/vendor/third_party/huge.rs" 2000
: > "$r1/ratchet.txt"
expect "exact 800-line file and ignored vendor/public pass" pass \
  "$check" --root "$r1" --ratchet "$r1/ratchet.txt"

# 2. Unratcheted 801-line file fails.
make_lines "$r1/crates/model/src/b.rs" 801
expect "unratcheted 801-line file fails" fail \
  "$check" --root "$r1" --ratchet "$r1/ratchet.txt"
rm "$r1/crates/model/src/b.rs"

# 3. Ratcheted file at exact budget passes.
make_lines "$r1/apps/macos/src/big.rs" 950
printf '950 apps/macos/src/big.rs\n' > "$r1/ratchet.txt"
expect "ratcheted file at exact budget passes" pass \
  "$check" --root "$r1" --ratchet "$r1/ratchet.txt"

# 4. Ratcheted file growing past budget fails.
make_lines "$r1/apps/macos/src/big.rs" 951
expect "ratcheted file growing past budget fails" fail \
  "$check" --root "$r1" --ratchet "$r1/ratchet.txt"

# 5. Ratcheted file shrinking requires tightening.
make_lines "$r1/apps/macos/src/big.rs" 900
expect "ratcheted file shrinking without tightening fails" fail \
  "$check" --root "$r1" --ratchet "$r1/ratchet.txt"

# 6. --tighten locks in the lower budget and passes.
expect "tighten lowers budget and passes" pass \
  "$check" --root "$r1" --ratchet "$r1/ratchet.txt" --tighten
grep -qx '900 apps/macos/src/big.rs' "$r1/ratchet.txt" || {
  echo "FAIL tighten did not write 900"
  failed=1
}

# 7. Graduated file (<= 800) fails until removed by --tighten.
make_lines "$r1/apps/macos/src/big.rs" 750
expect "graduated file still in ratchet fails" fail \
  "$check" --root "$r1" --ratchet "$r1/ratchet.txt"
expect "tighten removes graduated file and passes" pass \
  "$check" --root "$r1" --ratchet "$r1/ratchet.txt" --tighten
! grep -q 'apps/macos/src/big.rs' "$r1/ratchet.txt" || {
  echo "FAIL tighten did not remove graduated file"
  failed=1
}

# 8. Missing file in ratchet fails.
printf '900 apps/macos/src/gone.rs\n' > "$r1/ratchet.txt"
expect "deleted file still in ratchet fails" fail \
  "$check" --root "$r1" --ratchet "$r1/ratchet.txt"

# 9. --base-ratchet rejects adding entries or raising budgets.
printf '900 apps/macos/src/big.rs\n' > "$r1/base.txt"
make_lines "$r1/apps/macos/src/big.rs" 920
printf '920 apps/macos/src/big.rs\n' > "$r1/ratchet.txt"
expect "base-ratchet rejects raised budget" fail \
  "$check" --root "$r1" --ratchet "$r1/ratchet.txt" --base-ratchet "$r1/base.txt"

make_lines "$r1/apps/macos/src/big.rs" 900
make_lines "$r1/apps/macos/src/new_big.rs" 850
printf '900 apps/macos/src/big.rs\n850 apps/macos/src/new_big.rs\n' > "$r1/ratchet.txt"
expect "base-ratchet rejects newly added entry" fail \
  "$check" --root "$r1" --ratchet "$r1/ratchet.txt" --base-ratchet "$r1/base.txt"

exit "$failed"
