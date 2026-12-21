#!/usr/bin/env bash
# Tests release-create.sh with a fake gh CLI in PATH.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
script="$here/release-create.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

mkdir -p "$tmp/bin"
dmg="$tmp/AgentScreen-0.1.60.dmg"
notes="$tmp/notes.md"
printf 'fake-dmg\n' > "$dmg"
printf '## Fixes\n\n- Example.\n' > "$notes"

cat > "$tmp/bin/gh" << 'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "$FAKE_GH_LOG"
case "${1:-} ${2:-}" in
  "release create")
    has_cat=0
    for arg in "$@"; do
      if [[ "$arg" == "--discussion-category" ]]; then
        has_cat=1
      fi
    done
    case "$FAKE_GH_MODE" in
      ok)
        echo "https://github.com/Fanzzzd/agent-screen/releases/tag/v0.1.60"
        exit 0
        ;;
      403_integration_fallback)
        if ((has_cat == 1)); then
          echo "HTTP 403: Resource not accessible by integration (https://api.github.com/repos/Fanzzzd/agent-screen/releases)" >&2
          exit 1
        fi
        echo "https://github.com/Fanzzzd/agent-screen/releases/tag/v0.1.60"
        exit 0
        ;;
      403_always)
        echo "HTTP 403: Resource not accessible by integration" >&2
        exit 1
        ;;
      403_after_release_created | 403_view_502)
        echo "HTTP 403: Resource not accessible by integration" >&2
        exit 1
        ;;
      422_bad_tag)
        echo "HTTP 422: Validation Failed (target_commitish)" >&2
        exit 1
        ;;
      missing_file_with_403_in_name)
        echo "open AgentScreen-0.403.0.dmg: no such file or directory" >&2
        exit 1
        ;;
      *)
        echo "unknown FAKE_GH_MODE: $FAKE_GH_MODE" >&2
        exit 99
        ;;
    esac
    ;;
  "release view")
    case "${FAKE_GH_VIEW:-not_found}" in
      exists)
        echo "v0.1.60"
        exit 0
        ;;
      not_found)
        echo "release not found" >&2
        exit 1
        ;;
      http_404)
        echo "HTTP 404: Not Found" >&2
        exit 1
        ;;
      http_502)
        echo "HTTP 502: Bad Gateway" >&2
        exit 1
        ;;
      *)
        echo "unknown FAKE_GH_VIEW: $FAKE_GH_VIEW" >&2
        exit 97
        ;;
    esac
    ;;
  *)
    echo "unexpected gh args: $*" >&2
    exit 98
    ;;
esac
EOF
chmod +x "$tmp/bin/gh"

failed=0
pass() { echo "ok   $1"; }
fail() { echo "FAIL $1: $2"; failed=1; }

run_case() {
  local name="$1" mode="$2" view_mode="$3"
  local log="$tmp/gh-$name.log"
  local out="$tmp/out-$name.txt"
  local err="$tmp/err-$name.txt"
  : > "$log"
  local rc=0
  PATH="$tmp/bin:$PATH" FAKE_GH_MODE="$mode" FAKE_GH_VIEW="$view_mode" FAKE_GH_LOG="$log" \
    "$script" 0.1.60 "$dmg" "deadbeef" "$notes" > "$out" 2> "$err" || rc=$?
  CASE_RC="$rc"
  CASE_LOG="$log"
  CASE_OUT="$out"
  CASE_ERR="$err"
}

# 1. Succeeds on first attempt with --discussion-category.
run_case ok ok not_found
if ((CASE_RC == 0)) && [[ "$(wc -l < "$CASE_LOG" | tr -d ' ')" == "1" ]] \
  && grep -q -- "--discussion-category Announcements" "$CASE_LOG" \
  && ! grep -q "::warning::" "$CASE_OUT"; then
  pass "succeeds directly when --discussion-category is accepted"
else
  fail "succeeds directly when --discussion-category is accepted" "rc=$CASE_RC log=$(cat "$CASE_LOG")"
fi

# 2. Falls back cleanly on HTTP 403 integration restriction when release is confirmed absent.
run_case fallback_not_found 403_integration_fallback not_found
if ((CASE_RC == 0)) \
  && [[ "$(grep -c '^release create ' "$CASE_LOG")" == "2" ]] \
  && grep -q '^release view v0.1.60$' "$CASE_LOG" \
  && ! tail -n 1 "$CASE_LOG" | grep -q -- "--discussion-category" \
  && grep -q "::warning::" "$CASE_OUT" \
  && grep -q "Resource not accessible by integration" "$CASE_ERR"; then
  pass "falls back without --discussion-category on HTTP 403 integration failure"
else
  fail "falls back without --discussion-category on HTTP 403 integration failure" "rc=$CASE_RC log=$(cat "$CASE_LOG") out=$(cat "$CASE_OUT")"
fi

# 3. Also falls back when gh release view reports HTTP 404.
run_case fallback_404 403_integration_fallback http_404
if ((CASE_RC == 0)) \
  && [[ "$(grep -c '^release create ' "$CASE_LOG")" == "2" ]] \
  && grep -q '^release view v0.1.60$' "$CASE_LOG" \
  && ! tail -n 1 "$CASE_LOG" | grep -q -- "--discussion-category"; then
  pass "falls back when gh release view reports HTTP 404"
else
  fail "falls back when gh release view reports HTTP 404" "rc=$CASE_RC log=$(cat "$CASE_LOG")"
fi

# 4. Does not mask a real 403 that persists without --discussion-category.
run_case 403_always 403_always not_found
if ((CASE_RC != 0)) && [[ "$(grep -c '^release create ' "$CASE_LOG")" == "2" ]]; then
  pass "fails if retry without --discussion-category also returns 403"
else
  fail "fails if retry without --discussion-category also returns 403" "rc=$CASE_RC log=$(cat "$CASE_LOG")"
fi

# 5. Does not retry if the release already exists after a partial failure.
run_case already_exists 403_after_release_created exists
if ((CASE_RC != 0)) \
  && [[ "$(grep -c '^release create ' "$CASE_LOG")" == "1" ]] \
  && grep -q '^release view v0.1.60$' "$CASE_LOG" \
  && ! grep -q "::warning::" "$CASE_OUT"; then
  pass "does not retry when release already exists"
else
  fail "does not retry when release already exists" "rc=$CASE_RC log=$(cat "$CASE_LOG")"
fi

# 6. Does not retry when gh release view fails with an inconclusive error (HTTP 502).
run_case view_502 403_view_502 http_502
if ((CASE_RC != 0)) \
  && [[ "$(grep -c '^release create ' "$CASE_LOG")" == "1" ]] \
  && grep -q '^release view v0.1.60$' "$CASE_LOG" \
  && ! grep -q "::warning::" "$CASE_OUT" \
  && grep -q "HTTP 502: Bad Gateway" "$CASE_ERR"; then
  pass "does not retry when gh release view fails with HTTP 502"
else
  fail "does not retry when gh release view fails with HTTP 502" "rc=$CASE_RC log=$(cat "$CASE_LOG") err=$(cat "$CASE_ERR")"
fi

# 7. Does not retry on non-403 errors (e.g. HTTP 422 bad tag/target).
run_case 422_bad_tag 422_bad_tag not_found
if ((CASE_RC != 0)) \
  && [[ "$(grep -c '^release create ' "$CASE_LOG")" == "1" ]] \
  && ! grep -q '^release view ' "$CASE_LOG" \
  && ! grep -q "::warning::" "$CASE_OUT"; then
  pass "does not retry on HTTP 422 validation errors"
else
  fail "does not retry on HTTP 422 validation errors" "rc=$CASE_RC log=$(cat "$CASE_LOG")"
fi

# 8. Does not confuse a bare 403 in a filename with an HTTP 403 error.
run_case bare_403_name missing_file_with_403_in_name not_found
if ((CASE_RC != 0)) \
  && [[ "$(grep -c '^release create ' "$CASE_LOG")" == "1" ]] \
  && ! grep -q '^release view ' "$CASE_LOG" \
  && ! grep -q "::warning::" "$CASE_OUT"; then
  pass "does not match bare 403 in filenames"
else
  fail "does not match bare 403 in filenames" "rc=$CASE_RC log=$(cat "$CASE_LOG")"
fi

# 9. Rejects a missing DMG before calling gh.
log_missing="$tmp/gh-missing-dmg.log"
: > "$log_missing"
if PATH="$tmp/bin:$PATH" FAKE_GH_MODE=ok FAKE_GH_LOG="$log_missing" \
  "$script" 0.1.60 "$tmp/does-not-exist.dmg" "deadbeef" "$notes" > /dev/null 2>&1; then
  fail "rejects missing DMG before calling gh" "expected non-zero exit"
elif [[ -s "$log_missing" ]]; then
  fail "rejects missing DMG before calling gh" "gh was called unexpectedly"
else
  pass "rejects missing DMG before calling gh"
fi

exit "$failed"
