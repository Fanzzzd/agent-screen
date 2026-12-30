#!/usr/bin/env bash
# Tests ci-paths.sh, which lets a change skip the macOS and Windows jobs,
# and checks that neither job reads a file it would skip.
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
expect "a research note" false "docs/research/ci-reliability.md"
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

# Skipped: what crates/mcp's tests compare, which Linux checks run.
expect "README.md" false "README.md"
expect "docs/clients.md" false "docs/clients.md"
expect "the agent snippet" false "docs/agents/AGENTS.md"
expect "a website page" false "apps/website/public/mcp-clients/index.html"
expect "a release's website and registry bump" false "apps/website/public/sitemap.xml
server.json"
# Skipped: what only Linux checks or no build reads.
expect "another workflow" false ".github/workflows/nightly.yml"
expect "a script Linux runs" false ".github/scripts/check-changeset.sh"
expect "the Linux e2e suite" false "tests/linux-e2e/run_e2e.py"
expect "a fuzz target" false "fuzz/fuzz_targets/a.rs"
expect "the pnpm workspace" false "package.json
pnpm-lock.yaml
turbo.json"

# Run: files the macOS job's tests read.
expect "the e2e script list" true "docs/DEVELOPMENT.md"
expect "the skill the app embeds" true "skills/agent-screen/SKILL.md"

# Run: code, CI and anything unknown.
expect "app source" true "apps/macos/src/main.rs"
expect "Markdown in the app" true "apps/macos/NOTES.md"
expect "Markdown in a crate" true "crates/mcp/README.md"
expect "vendored Markdown" true "vendor/gpui_renderer_metal/README.md"
expect "the CI workflow" true ".github/workflows/ci.yml"
expect "the Linux app" true "apps/linux/src/main.rs"
expect "the Windows app" true "apps/windows/src/main.rs"
expect "the toolchain" true "rust-toolchain.toml"
expect "nextest's settings" true ".config/nextest.toml"
expect "the lint ratchet" true ".config/lint-ratchet.txt"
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

# Every script the macOS and Windows jobs run, and every script or module
# those use, must run them when it changes.
jobs="$(awk '/^  [a-z].*:$/ { job = $1 } job == "rust:" || job == "windows:"' "$root/.github/workflows/ci.yml")"
scripts="$(grep -oE '\.github/scripts/[a-z_-]+\.(sh|py)' <<<"$jobs" | sort -u)"
[[ "$(wc -l <<<"$scripts")" -ge 3 ]] || { echo "FAIL found too few scripts in the macOS job: $scripts"; failed=1; }
for path in $scripts; do
  expect "the macOS job runs $path" true "$path"
  while IFS= read -r used; do
    [[ -f "$here/$used" ]] && expect "$path uses $used" true ".github/scripts/$used"
  done < <({ grep -oE '^(from|import) [a-z_]+' "$root/$path" | sed 's/.* //; s/$/.py/'; grep -oE '[a-z_-]+\.(sh|py)' "$root/$path"; } | sort -u)
done

# A Rust test that reads a repository file outside its crate joins
# CARGO_MANIFEST_DIR with ../.., or calls the e2e crate's root(), and names
# the file in a string. Each such path must run the macOS build, except in
# the crates Linux checks always test. The e2e binaries under tests/e2e/src/bin read repository files only when a
# script runs, which CI never does.
# Shipped code that embeds a file from outside its crate, in any crate.
while IFS= read -r path; do
  expect "shipped code embeds $path" true "$path"
done < <(grep -rhoE --include='*.rs' 'include_(str|bytes)!\([^)]*"[^"]*(\.\./)+(skills|docs|\.github|tests/linux-e2e|fuzz)/[^"]+"' "$root/crates" "$root/apps" |
  sed -E 's/.*(\.\.\/)+//; s/"$//' | sort -u)

seen=0
while IFS= read -r file; do
  [[ "$file" == "$root"/tests/e2e/src/bin/* ]] && continue
  [[ "$file" =~ ^"$root"/crates/(model|store|mcp|ui)/ ]] && continue
  # Its paths are examples it sorts by area; it opens only Rust sources.
  [[ "$file" == "$root"/tests/e2e/src/select/* ]] && continue
  grep -qE '"\.\./\.\."|root\(\)' "$file" || continue
  while IFS= read -r path; do
    seen=$((seen + 1))
    probe="$path"
    [[ "$path" == *.* ]] || probe="$path/x"
    expect "${file#"$root"/} reads $path" true "$probe"
  done < <(grep -oE '"[A-Za-z0-9_.-]+(/[A-Za-z0-9_.-]+)*"' "$file" | tr -d '"' |
    grep -E '/|\.(md|txt|html|xml|json|toml)$' | grep -vE '^\.\./' | sort -u)
done < <(grep -rlE --include='*.rs' 'CARGO_MANIFEST_DIR|root\(\)' "$root/crates" "$root/apps/macos" "$root/tests/e2e/src")
if ((seen < 1)); then
  echo "FAIL the scan found no repository path in Rust tests; it should see docs/DEVELOPMENT.md"
  failed=1
fi

exit "$failed"
