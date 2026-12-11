#!/usr/bin/env bash
# Self-tests for check-ratchets-shrink.sh on a synthetic repository with
# stub checkers that record their calls.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
check="$here/check-ratchets-shrink.sh"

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

# Stub checkers: log the call, fail when STUB_FAIL names them.
stubs="$tmp/stubs"
mkdir -p "$stubs"
for name in check-file-lines.py check-lint-ratchet.py check-architecture.py; do
  cat > "$stubs/$name" <<EOF
#!/usr/bin/env bash
echo "$name \$*" >> "$tmp/calls"
[[ "\${STUB_FAIL:-}" != "$name" ]]
EOF
  chmod +x "$stubs/$name"
done

repo="$tmp/repo"
git init -q "$repo"
cd "$repo"
git config user.email test@example.com
git config user.name test
echo base > README
git add README
git commit -qm base
git branch before-ratchets

mkdir -p .github/scripts .config
printf '900 src/big.rs\n' > .github/scripts/file-lines-ratchet.txt
printf '1 clippy::unwrap_used src/a.rs\n' > .config/lint-ratchet.txt
git add .
git commit -qm ratchets
git branch with-ratchets

run() { RATCHET_CHECKERS="$stubs" "$check" "$@"; }
calls() { cat "$tmp/calls" 2>/dev/null || true; }

: > "$tmp/calls"
expect "a base with no ratchets passes: the pull request adds them" pass run before-ratchets
[[ -z "$(calls)" ]] || { echo "FAIL no checker runs without base ratchets: $(calls)"; failed=1; }

: > "$tmp/calls"
expect "a base with ratchets compares them" pass run with-ratchets
if grep -q '^check-file-lines.py --base-ratchet ' "$tmp/calls" \
  && grep -q '^check-lint-ratchet.py --base-ratchet .* --base-only$' "$tmp/calls" \
  && ! grep -q '^check-architecture.py' "$tmp/calls"; then
  echo "ok   each ratchet the base has is compared, the missing one skipped"
else
  echo "FAIL wrong checker calls: $(calls)"
  failed=1
fi

expect "a ratchet that grew fails" fail env STUB_FAIL=check-lint-ratchet.py RATCHET_CHECKERS="$stubs" "$check" with-ratchets
expect "an unknown base fails" fail run no-such-branch
expect "no base argument fails" fail run

exit "$failed"
