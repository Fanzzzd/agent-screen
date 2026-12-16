#!/usr/bin/env bash
# Tests ci-paths.sh, which lets a documentation-only PR or main push skip the
# macOS build, and checks that no Rust test reads a file it would skip.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
check="$here/ci-paths.sh"
root="$(cd "$here/../.." && pwd)"

failed=0
expect() { # <name> <true|false> <changed paths, one per line>
  local got
  got="$("$check" <<<"$3" 2>/dev/null)"
  if [[ "$got" == "macos=$2" ]]; then
    echo "ok   $1"
  else
    echo "FAIL $1: want macos=$2, got $got"
    failed=1
  fi
}

# Skipped: documentation, the website, the issue forms.
expect "an ADR" false "docs/adr/0001-skylight-input.md"
expect "a docs page" false "docs/aerospace.md"
expect "a docs image" false "docs/media/hero.png"
expect "the website's worker" false "apps/website/src/index.ts"
expect "a website script" false "apps/website/scripts/version-media.mjs"
expect "an issue form" false ".github/ISSUE_TEMPLATE/bug_report.yml"
expect "root Markdown" false "CONTRIBUTING.md
CONTEXT.md
CHANGELOG.md"
expect "a changeset" false ".changeset/keep-window.md"
expect "an e2e note" false "tests/e2e/README.md"
expect "docs and website together" false "docs/REPORTING_BUGS.md
apps/website/package.json
SECURITY.md"

# Run: files the macOS job's tests read.
expect "README.md" true "README.md"
expect "docs/clients.md" true "docs/clients.md"
expect "the agent snippet" true "docs/agents/AGENTS.md"
expect "the skill" true "skills/agent-screen/SKILL.md"
expect "a website page" true "apps/website/public/mcp-clients/index.html"
expect "llms.txt" true "apps/website/public/llms.txt"
expect "the e2e script list" true "docs/DEVELOPMENT.md"

# Run: code, CI and anything unknown.
expect "app source" true "apps/macos/src/main.rs"
expect "Markdown in the app" true "apps/macos/NOTES.md"
expect "Markdown in a crate" true "crates/mcp/README.md"
expect "vendored Markdown" true "vendor/gpui_apple/README.md"
expect "a workflow" true ".github/workflows/ci.yml"
expect "a CI script" true ".github/scripts/ci-paths.sh"
expect "Cargo.lock" true "Cargo.lock"
expect "an e2e script" true "tests/e2e/src/bin/robust.rs"
expect "a docs change with code" true "docs/DEVELOPMENT.md
crates/model/src/lib.rs"
expect "a file renamed out of the docs" true "docs/old.md
crates/model/src/old.rs"
expect "no path" true ""

# A list longer than a pipe's buffer: the classifier reads it all, so the
# writer never dies of SIGPIPE under pipefail.
long() { echo crates/model/src/lib.rs; for i in $(seq 20000); do echo "docs/page-$i.md"; done; }
tmp="$(mktemp)"
set +e
long | "$check" >"$tmp" 2>/dev/null
codes="${PIPESTATUS[*]}"
set -e
out="$(cat "$tmp")"
if [[ "$out" == macos=true && "$codes" == "0 0" ]]; then
  echo "ok   a long list is read to the end"
else
  echo "FAIL a long list: got $out, exit codes $codes"
  failed=1
fi

# Given two commits, the script runs git diff itself. When git fails after
# listing some paths, it fails and prints no answer, so the build runs.
fake="$(mktemp -d)"
trap 'rm -f "$tmp"; rm -rf "$fake"' EXIT
cat >"$fake/git" <<'GIT'
#!/usr/bin/env bash
if [[ "$1" == cat-file ]]; then
  [[ "$3" != 'missing^{commit}' ]]
  exit
fi
if [[ -n "${WANT_RANGE:-}" && "$*" != "diff --name-only --no-renames $WANT_RANGE" ]]; then
  echo "Unexpected diff: $*" >&2
  exit 1
fi
printf '%b' "$FAKE_DIFF"
exit "${FAKE_EXIT:-0}"
GIT
chmod +x "$fake/git"
diff_case() { # <name> <want stdout> <want exit 0|fail> <git output> <git exit>
  local out code=0
  out="$(PATH="$fake:$PATH" FAKE_DIFF="$4" FAKE_EXIT="$5" "$check" base head 2>/dev/null)" || code=fail
  if [[ "$out" == "$2" && "$code" == "$3" ]]; then
    echo "ok   $1"
  else
    echo "FAIL $1: want '$2' and exit $3, got '$out' and exit $code"
    failed=1
  fi
}
diff_case "a docs-only diff" macos=false 0 'docs/a.md\nCONTEXT.md\n' 0
diff_case "a code diff" macos=true 0 'docs/a.md\ncrates/model/src/lib.rs\n' 0
diff_case "git fails after listing docs" "" fail 'docs/a.md\n' 128

event_case() {
  local out
  out="$(PATH="$fake:$PATH" GITHUB_EVENT_NAME="$1" GITHUB_REF="refs/heads/$2" \
    BEFORE="$3" AFTER=tip WANT_RANGE="$4" FAKE_DIFF="$5" "$check" --event 2>/dev/null)"
  if [[ "$out" != "macos=$6" ]]; then
    echo "FAIL $1 $2 $3: expected macos=$6, got $out"
    failed=1
  fi
}
event_case pull_request main '' 'HEAD^1 HEAD' docs/page.md false
event_case push main before 'before tip' docs/page.md false
event_case push main before 'before tip' 'crates/model/src/lib.rs\ndocs/page.md' true
event_case push main missing '' docs/page.md true
event_case push release before '' docs/page.md true
event_case workflow_dispatch main '' '' docs/page.md true

# A Rust test that reads a repository file outside its crate joins
# CARGO_MANIFEST_DIR with ../.., or calls the e2e crate's root(), and names
# the file in a string. Each such path must run the macOS build. The e2e
# binaries under tests/e2e/src/bin read repository files only when a
# script runs, which CI never does.
seen=0
while IFS= read -r file; do
  [[ "$file" == "$root"/tests/e2e/src/bin/* ]] && continue
  grep -qE '"\.\./\.\."|root\(\)' "$file" || continue
  while IFS= read -r path; do
    seen=$((seen + 1))
    probe="$path"
    [[ "$path" == *.* ]] || probe="$path/x"
    expect "${file#"$root"/} reads $path" true "$probe"
  done < <(grep -oE '"[A-Za-z0-9_.-]+(/[A-Za-z0-9_.-]+)*"' "$file" | tr -d '"' |
    grep -E '/|\.(md|txt|html|xml|json|toml)$' | grep -vE '^\.\./' | sort -u)
done < <(grep -rlE --include='*.rs' 'CARGO_MANIFEST_DIR|root\(\)' "$root/crates" "$root/apps/macos" "$root/tests/e2e/src")
if ((seen < 6)); then
  echo "FAIL the scan found $seen repository paths in Rust tests; it should see at least 6"
  failed=1
fi

exit "$failed"
