#!/usr/bin/env bash
# Tests release-nightly.sh and release-commit.sh on a scratch repository
# shaped like main, with a local bare repository as origin and stand-ins
# for knope and gh on PATH: no network. The knope stand-in does what
# knope.toml's prepare-release workflow does.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
pick="$here/release-nightly.sh"
find_commit="$here/release-commit.sh"
check="$here/check-promoted.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
export GIT_AUTHOR_NAME=test GIT_AUTHOR_EMAIL=test@example.com
export GIT_COMMITTER_NAME=test GIT_COMMITTER_EMAIL=test@example.com
export GITHUB_REPOSITORY=o/r
unset GITHUB_OUTPUT SOAK_SECONDS

mkdir "$tmp/bin"
# knope prepare-release: a release branch on HEAD with the next patch,
# a CHANGELOG.md section from the changesets, which it deletes.
cat > "$tmp/bin/knope" << 'KNOPE'
#!/usr/bin/env bash
set -euo pipefail
[[ "$1" == prepare-release ]] || { echo "unexpected knope $*" >&2; exit 1; }
git switch -q -c release
old="$(awk -F'"' '/^version/ { print $2; exit }' apps/macos/Cargo.toml)"
new="${old%.*}.$((${old##*.} + 1))"
for f in apps/{macos,linux,windows}/Cargo.toml crates/{model,mcp,ui}/Cargo.toml Cargo.lock; do
  sed -i.bak "s/^version = \"$old\"$/version = \"$new\"/" "$f"
  rm "$f.bak"
done
{
  printf '## %s\n\n' "$new"
  for c in .changeset/*.md; do echo "- $(tail -n 1 "$c")"; done
  echo
  cat CHANGELOG.md 2> /dev/null || true
} > CHANGELOG.new
mv CHANGELOG.new CHANGELOG.md
git rm -q .changeset/*.md
git add -A
git commit -qm "chore(release): Agent Screen $new"
git push -q --force origin release
KNOPE
# gh, after its --jq filter:
# - api repos/o/r/commits/<sha>/pulls: the lines of $FAKE_PULLS whose first
#   word is <sha>, without it;
# - api repos/o/r/releases/tags/<tag>: found when $FAKE_RELEASED names it;
# - pr list: an open pull request at origin's release branch, unless
#   $FAKE_NO_PR, as when knope pushed it and then failed to open one.
cat > "$tmp/bin/gh" << 'GH'
#!/usr/bin/env bash
[[ -n "${FAKE_GH_FAIL:-}" ]] && { echo "HTTP 502" >&2; exit 1; }
if [[ "$1 $2" == "pr list" ]]; then
  [[ -n "${FAKE_NO_PR:-}" ]] || git rev-parse -q --verify refs/remotes/origin/release || true
  exit 0
fi
case "$2" in
  repos/o/r/releases/tags/*)
    [[ " ${FAKE_RELEASED:-} " == *" ${2#repos/o/r/releases/tags/} "* ]] || { echo "gh: Not Found (HTTP 404)" >&2; exit 1; }
    echo 1
    ;;
  repos/o/r/commits/*/pulls)
    sha="${2#repos/o/r/commits/}"
    sha="${sha%/pulls}"
    printf '%b' "${FAKE_PULLS:-}" | awk -v sha="$sha" '$1 == sha { print $2, $3 }'
    ;;
  *) echo "unexpected gh $*" >&2; exit 1 ;;
esac
GH
chmod +x "$tmp/bin/knope" "$tmp/bin/gh"
export PATH="$tmp/bin:$PATH"

git init -q --bare -b main "$tmp/origin.git"
git clone -q "$tmp/origin.git" "$tmp/main" 2> /dev/null
cd "$tmp/main"

# A fixed clock: the nightlies below are published hours before it.
export NOW=1765800000
hour=3600

set_version() { # <version>
  mkdir -p apps/{macos,windows,linux} crates/{model,mcp,ui}
  printf '[package]\nname = "agent-screen"\nversion = "%s"\n' "$1" > apps/macos/Cargo.toml
  printf '[package]\nname = "agent-screen-model"\nversion = "%s"\n' "$1" > crates/model/Cargo.toml
  printf '[[package]]\nname = "agent-screen"\nversion = "%s"\n' "$1" > Cargo.lock
  local component path
  for component in linux windows mcp ui; do
    case "$component" in
      linux|windows) path="apps/$component" ;;
      *) path="crates/$component" ;;
    esac
    printf '[package]\nname = "agent-screen-%s"\nversion = "%s"\n' "$component" "$1" > "$path/Cargo.toml"
    printf '\n[[package]]\nname = "agent-screen-%s"\nversion = "%s"\n' "$component" "$1" >> Cargo.lock
  done
  git add -A
}
# A fix with its changeset, merged to main.
changeset() { # <name>
  mkdir -p .changeset apps/macos/src
  echo "$1" >> apps/macos/src/main.rs
  printf -- '---\ndefault: patch\n---\n\n%s\n' "$1" > ".changeset/$1.md"
  git add -A
  git commit -qm "fix: $1"
  git push -q origin main
}
# An annotated nightly tag at HEAD, published <hours> before NOW.
nightly() { # <version> <hours ago>
  GIT_COMMITTER_DATE="@$((NOW - $2 * hour)) +0000" git tag -a -m "Nightly $1" "nightly-build/$1"
}

failed=0
pass() { echo "ok   $1"; }
fail() {
  echo "FAIL $1: $2"
  failed=1
}
# Runs a script; ran_status and ran_out hold its exit and output.
run() {
  ran_status=0
  ran_out="$("$@" 2>&1)" || ran_status=$?
}
expect() { # <name> <want status> <want output substring> <command...>
  local name="$1" want="$2" substring="$3"
  shift 3
  run "$@"
  if [[ "$ran_status" == "$want" && "$ran_out" == *"$substring"* ]]; then
    pass "$name"
  else
    fail "$name" "want exit $want with '$substring', got exit $ran_status:"
    sed 's/^/     /' <<< "$ran_out"
  fi
}
# The release branch as prepare-release.yml builds it: pick, then knope.
prepare() { # <release-nightly.sh args...>
  git checkout -q main
  run "$pick" "$@"
  [[ "$ran_out" == *"update=true"* ]] || return 0
  knope prepare-release
  git fetch -q origin
  git checkout -q main
  git branch -q -D release
}

mkdir -p .changeset
touch .changeset/.gitkeep
set_version 0.1.54
git commit -qm "chore(release): Agent Screen 0.1.54"
git tag v0.1.54
git push -q origin main
FAKE_RELEASED=v0.1.54 expect "recover a published macOS-only tag" 0 "macos_only=true" "$find_commit"
expect "a tag alone does not authorize macOS-only recovery" 0 "promote=true" "$find_commit"
mkdir -p apps/{windows,linux}/scripts
echo 'param([switch]$SkipBuild)' > apps/windows/scripts/package-beta.ps1
changeset first-fix
nightly old-macos 7
expect "reject a soaked macOS-only nightly before checkout" 1 "Linux and Windows packagers" "$pick"
expect "skip_soak cannot bypass packaging" 1 "Linux and Windows packagers" "$pick" --skip-soak
expect "reject an older promotion at release time" 1 "Linux and Windows packagers" "$check" --skip-soak
git checkout -q main
echo '#!/bin/bash' > apps/linux/scripts/package.sh
chmod +x apps/linux/scripts/package.sh
git add apps/linux/scripts/package.sh
git commit -qm "add Linux packaging"
git push -q origin main
nightly old-windows 6
echo 'param([string]$Version)' > apps/windows/scripts/package-beta.ps1
git commit -qam "support -Version"
git push -q origin main
expect "check the nightly's Windows parameter even when main has it" 1 "Linux and Windows packagers" "$pick"
git checkout -q main
nightly 0.1.55-nightly.20261215.1 5
n1="$(git rev-parse HEAD)"
# main moves on after the nightly, with a changeset for the next release.
changeset second-fix
nightly 0.1.55-nightly.20261215.2 1


# The newest nightly is too fresh: the older soaked one is the release.
expect "an older soaked nightly while the newest soaks" 0 "commit=$n1" "$pick"
if [[ "$ran_out" == *"0.1.55-nightly.20261215.2, published 60 minutes ago"* ]]; then
  pass "names the nightly still soaking"
else
  fail "names the nightly still soaking" "$ran_out"
fi
if [[ "$(git rev-parse HEAD)" == "$n1" ]]; then
  pass "checks the nightly out for knope"
else
  fail "checks the nightly out for knope" "HEAD is $(git rev-parse HEAD)"
fi

prepare
r1="$(git rev-parse refs/remotes/origin/release)"
if [[ "$(git rev-parse "$r1^")" == "$n1" ]]; then
  pass "the release branch is the nightly plus one commit"
else
  fail "the release branch is the nightly plus one commit" "parent $(git rev-parse "$r1^")"
fi
expect "the release branch passes check-promoted" 0 "nightly=nightly-build/0.1.55-nightly.20261215.1" "$check" "$r1"
expect "a run on the same nightly leaves an open pull request alone" 0 "already sits on" "$pick"
# knope pushed the branch, then failed to open the pull request.
FAKE_NO_PR=1 expect "a branch with no open pull request is rebuilt" 0 "update=true" "$pick"
FAKE_GH_FAIL=1 expect "GitHub does not say whether the pull request is open" 1 "Could not ask GitHub" "$pick"

# Squashed onto main, as the ruleset merges it.
git checkout -q main
git merge -q --squash refs/remotes/origin/release > /dev/null 2>&1
git commit -qm "chore(release): Agent Screen 0.1.55 (#551)"
squash="$(git rev-parse HEAD)"
git push -q origin main
git push -q origin "$r1:refs/pull/551/head"
# A run picked the nightly before this merge, and knope pushes after it.
# A later commit date makes knope's commit differ from the branch's, or
# git would have nothing to push and run no hook. A global hooksPath, as
# a runner may set, must not hide the hook.
git checkout -q --detach "$n1"
printf '[core]\n\thooksPath = %s\n' "$tmp/no-hooks" > "$tmp/global-config"
GIT_CONFIG_GLOBAL="$tmp/global-config" GIT_COMMITTER_DATE="@$((NOW + hour)) +0000" run knope prepare-release
if [[ "$ran_status" != 0 && "$ran_out" == *"main is at 0.1.55 now, not 0.1.54"* &&
  "$(git rev-parse refs/remotes/origin/release)" == "$r1" ]]; then
  pass "a release merged after the pick stops the push"
else
  fail "a release merged after the pick stops the push" "exit $ran_status: $ran_out"
fi
git checkout -q main
git branch -q -D release
if [[ -f .changeset/second-fix.md && ! -f .changeset/first-fix.md ]]; then
  pass "a changeset added after the nightly stays for the next release"
else
  fail "a changeset added after the nightly stays for the next release" "$(ls .changeset)"
fi
if grep -qx second-fix apps/macos/src/main.rs; then
  pass "main keeps the code it gained after the nightly"
else
  fail "main keeps the code it gained after the nightly" "$(cat apps/macos/src/main.rs)"
fi
if grep -q '^version = "0.1.55"$' apps/macos/Cargo.toml && grep -q -- '- first-fix' CHANGELOG.md &&
  ! grep -q -- '- second-fix' CHANGELOG.md; then
  pass "main gets the version and the nightly's notes only"
else
  fail "main gets the version and the nightly's notes only" "$(cat CHANGELOG.md)"
fi

# release.yml builds and tags the pull request's head, not the squash.
export FAKE_PULLS="$squash 551 $r1\n"
expect "the release builds the pull request's head" 0 "commit=$r1" "$find_commit"
if [[ "$ran_out" == *"ref=refs/pull/551/head"* ]]; then
  pass "checks it out by its pull ref"
else
  fail "checks it out by its pull ref" "$ran_out"
fi
changeset third-fix
expect "a later main still finds the release's head" 0 "commit=$r1" "$find_commit"
FAKE_PULLS="" expect "a version set without a pull request" 0 "commit=$squash" "$find_commit"
FAKE_GH_FAIL=1 expect "GitHub does not answer" 1 "Not guessing" "$find_commit"
FAKE_PULLS="$squash 551 $n1\n" expect "the pull ref is not the merged head" 1 "but GitHub says #551 merged" "$find_commit"
git push -q origin "$n1:refs/pull/552/head"
FAKE_PULLS="$squash 552 $n1\n" expect "a head without the release's version" 1 "not 0.1.55" "$find_commit"

# A tagged version, as when a release failed partway: its tag's commit,
# checked for promotion unless its GitHub release exists.
git tag v0.1.55 "$r1"
expect "a tagged version builds its tag" 0 "ref=refs/tags/v0.1.55" "$find_commit"
if [[ "$ran_out" == *"commit=$r1"* && "$ran_out" == *"promote=true"* ]]; then
  pass "an unreleased tag is checked for promotion"
else
  fail "an unreleased tag is checked for promotion" "$ran_out"
fi
FAKE_RELEASED=v0.1.55 expect "a released tag is finished without the check" 0 "promote=false" "$find_commit"
FAKE_RELEASED=v0.1.55 expect "retry all packages for a modern tag" 0 "macos_only=false" "$find_commit"
FAKE_GH_FAIL=1 expect "GitHub does not say whether the tag is released" 1 "Could not ask GitHub" "$find_commit"
git tag -f v0.1.55 "$n1" > /dev/null
expect "a tag on a commit of another version" 1 "Not releasing it" "$find_commit"
git tag -d v0.1.55 > /dev/null
unset FAKE_PULLS

# After the release, the soaked nightlies hold the old version: nothing to
# do until a nightly of the new main soaks.
expect "no nightly since the last release" 0 "update=false" "$pick"
if [[ "$ran_out" == *"not a nightly of main since 0.1.55"* ]]; then
  pass "skips nightlies of an earlier version"
else
  fail "skips nightlies of an earlier version" "$ran_out"
fi
# Prepare release run from an older ref still reads origin's main.
git checkout -q --detach "$n1"
expect "a run from an older ref picks no older nightly" 0 "not a nightly of main since 0.1.55" "$pick" --regenerate
if [[ "$ran_out" == *"update=false"* ]]; then
  pass "a run from an older ref leaves the branch"
else
  fail "a run from an older ref leaves the branch" "$ran_out"
fi
git checkout -q main
git push -q origin --delete release
git fetch -q --prune origin

# A fresh nightly of the new main.
nightly 0.1.56-nightly.20261215.3 1
n3="$(git rev-parse HEAD)"
expect "no soaked nightly at all" 0 "update=false" "$pick"
if [[ "$ran_out" == *"has run 2 h yet. The newest is nightly-build/0.1.56-nightly.20261215.3"* ]]; then
  pass "says which nightly is still soaking"
else
  fail "says which nightly is still soaking" "$ran_out"
fi
SOAK_SECONDS=1800 expect "a shorter soak" 0 "commit=$n3" "$pick"

# A security fix: skip_soak takes the fresh nightly; a later run keeps it.
prepare --skip-soak
if [[ "$(git rev-parse refs/remotes/origin/release^)" == "$n3" ]]; then
  pass "skip_soak builds the release on a fresh nightly"
else
  fail "skip_soak builds the release on a fresh nightly" "$ran_out"
fi
expect "a run on the same nightly leaves the branch" 0 "already sits on" "$pick" --skip-soak
expect "--regenerate rebuilds it" 0 "update=true" "$pick" --skip-soak --regenerate
git checkout -q main
# knope pushed the skip_soak branch and failed to open the pull request,
# before any nightly of this version has soaked.
FAKE_NO_PR=1 expect "a failed skip_soak pull request is rebuilt before any nightly soaks" 0 "commit=$n3" "$pick"
git checkout -q main
expect "with its pull request open, nothing soaked leaves it" 0 "already sits on" "$pick"

# A soaked older nightly does not replace the newer one skip_soak chose.
git checkout -q main
git reset -q --hard "$n3^"
nightly 0.1.56-nightly.20261215.0 4
git reset -q --hard "$n3"
expect "keeps the newer nightly skip_soak chose" 0 "keeping it" "$pick"
# knope pushed the skip_soak branch, then failed to open the pull request.
FAKE_NO_PR=1 expect "a failed skip_soak pull request is rebuilt on its nightly" 0 "commit=$n3" "$pick"
git checkout -q main
expect "a plain --regenerate keeps the newer nightly" 0 "commit=$n3" "$pick" --regenerate
git checkout -q main

# A soaked nightly with no changesets has nothing to release.
git push -q origin --delete release
git fetch -q --prune origin
git rm -q .changeset/second-fix.md .changeset/third-fix.md
git commit -qm "chore: drop changesets"
git push -q origin main
nightly 0.1.56-nightly.20261215.4 3
expect "a soaked nightly without changesets" 0 "no changesets" "$pick"

# A lightweight tag says nothing of when it published.
git tag nightly-build/0.1.56-nightly.20261215.5
SOAK_SECONDS=86400 expect "a lightweight nightly tag does not count" 0 "not an annotated tag" "$pick"

exit "$failed"
