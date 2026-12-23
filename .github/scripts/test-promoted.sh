#!/usr/bin/env bash
# Tests check-promoted.sh on a scratch repository shaped like main: nightly
# tags as nightly.yml pushes them, and release commits as knope's release
# pull request writes them, squashed onto main.
set -euo pipefail

check="$(cd "$(dirname "$0")" && pwd)/check-promoted.sh"
repo="$(mktemp -d)"
trap 'rm -rf "$repo"' EXIT
cd "$repo"

export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
export GIT_AUTHOR_NAME=test GIT_AUTHOR_EMAIL=test@example.com
export GIT_COMMITTER_NAME=test GIT_COMMITTER_EMAIL=test@example.com
unset GITHUB_OUTPUT SOAK_SECONDS
git init -q -b main

# A fixed clock: the nightlies below are published hours before it.
export NOW=1765800000
hour=3600

set_version() { # <version>
  mkdir -p apps/{macos,windows,linux} crates/{model,mcp,ui}
  printf '[package]\nname = "agent-screen"\nversion = "%s"\n\n[dependencies]\nfoo = "1.0.0"\n' "$1" > apps/macos/Cargo.toml
  printf '[package]\nname = "agent-screen-model"\nversion = "%s"\n' "$1" > crates/model/Cargo.toml
  printf '[[package]]\nname = "agent-screen"\nversion = "%s"\n\n[[package]]\nname = "foo"\nversion = "1.0.0"\nchecksum = "aaa"\n' "$1" > Cargo.lock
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
# A fix with its changeset, as a pull request merges it.
changeset() { # <name>
  mkdir -p .changeset apps/macos/src
  echo "$1" >> apps/macos/src/main.rs
  printf -- '---\ndefault: patch\n---\n\n%s\n' "$1" > ".changeset/$1.md"
  git add -A
  git commit -qm "fix: $1"
}
# An annotated nightly tag at HEAD, published <hours> before NOW.
# nightly.yml also moves the rolling tag `nightly` there.
nightly() { # <version> <hours ago>
  GIT_COMMITTER_DATE="@$((NOW - $2 * hour)) +0000" git tag -a -m "Nightly $1" "nightly-build/$1"
  git tag -f nightly > /dev/null
}
# knope's release commit on top of HEAD: versions, changelog, changesets.
release() { # <version>
  set_version "$1"
  printf '## %s\n\n- notes\n' "$1" >> CHANGELOG.md
  git rm -q -r --ignore-unmatch .changeset
  git add -A
  git commit -qm "chore(release): Agent Screen $1"
}

failed=0
expect() { # <name> <want status> <want output substring> <args...>
  local name="$1" want="$2" substring="$3" got status=0
  shift 3
  got="$("$check" "$@" 2>&1)" || status=$?
  if [[ "$status" == "$want" && "$got" == *"$substring"* ]]; then
    echo "ok   $name"
  else
    echo "FAIL $name: want exit $want with '$substring', got exit $status:"
    sed 's/^/     /' <<< "$got"
    failed=1
  fi
}

mkdir -p apps/{linux,windows}/scripts
echo '#!/bin/bash' > apps/linux/scripts/package.sh
chmod +x apps/linux/scripts/package.sh
echo 'param([string]$Version)' > apps/windows/scripts/package-beta.ps1
set_version 0.1.40
git commit -qm "chore(release): Agent Screen 0.1.40"
git tag v0.1.40
changeset first-fix
nightly 0.1.41-nightly.20261201.1 5
base="$(git rev-parse HEAD)"

git checkout -qb release
release 0.1.41
expect "a release of a soaked nightly" 0 "nightly=nightly-build/0.1.41-nightly.20261201.1"
git checkout -q main

# Squashed onto main, the release commit has the same tree.
git merge -q --squash release > /dev/null
git commit -qm "chore(release): Agent Screen 0.1.41 (#1)"
squashed="$(git rev-parse HEAD)"
expect "the squashed release on main" 0 "nightly=nightly-build/0.1.41-nightly.20261201.1"

# main moved after the nightly: the release pull request carries code that
# never ran as a nightly.
git reset -q --hard "$base"
changeset second-fix
git checkout -qB release
release 0.1.41
expect "a release with a commit after the nightly" 1 "No nightly was built from"
expect "names what differs from the newest nightly" 1 "apps/macos/src/main.rs"
expect "skip_soak still needs a nightly" 1 "No nightly was built from" --skip-soak

# A nightly of the new main, too fresh.
git checkout -q main
nightly 0.1.41-nightly.20261201.2 1
git checkout -q release
expect "a nightly younger than the soak" 1 "published 60 minutes ago"
expect "skip_soak takes a fresh nightly" 0 "nightly=nightly-build/0.1.41-nightly.20261201.2" --skip-soak
SOAK_SECONDS=1800 expect "a shorter soak" 0 "nightly=nightly-build/0.1.41-nightly.20261201.2"

# Two nightlies of the same code: the older one counts once it soaks.
git checkout -q main
git tag -d nightly-build/0.1.41-nightly.20261201.2 > /dev/null
nightly 0.1.41-nightly.20261201.2 3
GIT_COMMITTER_DATE="@$((NOW - 1 * hour)) +0000" git tag -a -m "Nightly" nightly-build/0.1.41-nightly.20261201.3
git checkout -q release
expect "an older nightly of the same code" 0 "nightly=nightly-build/0.1.41-nightly.20261201.2"

# A lightweight tag says nothing of when it was published.
git checkout -q main
git tag -d nightly-build/0.1.41-nightly.20261201.2 nightly-build/0.1.41-nightly.20261201.3 > /dev/null
git tag nightly-build/0.1.41-nightly.20261201.4
git checkout -q release
expect "a lightweight nightly tag does not count" 1 "not an annotated tag"

# The release may change version lines only, not a dependency.
git checkout -q main
git tag -d nightly-build/0.1.41-nightly.20261201.4 > /dev/null
nightly 0.1.41-nightly.20261201.5 5
git checkout -q release
for platform in linux windows; do
  echo 'unexpected = true' >> "apps/$platform/Cargo.toml"
  git commit -qam "change $platform manifest"
  expect "non-version change to $platform" 1 "No nightly was built from"
  git reset -q --hard HEAD^
done
sed -i.bak 's/^checksum = "aaa"$/checksum = "bbb"/' Cargo.lock
sed -i.bak 's/^version = "1.0.0"$/version = "1.0.1"/' Cargo.lock
rm Cargo.lock.bak
git commit -qam "chore(release): Agent Screen 0.1.41"
expect "a dependency bump in Cargo.lock" 1 "No nightly was built from"
git reset -q --hard HEAD^
sed -i.bak 's/^foo = "1.0.0"$/foo = "1.0.1"/' apps/macos/Cargo.toml
rm apps/macos/Cargo.toml.bak
git commit -qam "chore(release): Agent Screen 0.1.41"
expect "a dependency bump in Cargo.toml" 1 "No nightly was built from"
git reset -q --hard HEAD^
printf '\n[dependencies.bar]\nversion = "2.0.0"\n' >> apps/macos/Cargo.toml
git commit -qam "pin bar"
nightly 0.1.41-nightly.20261201.6 5
sed -i.bak 's/^version = "2.0.0"$/version = "2.0.1"/' apps/macos/Cargo.toml
rm apps/macos/Cargo.toml.bak
git commit -qam "chore(release): Agent Screen 0.1.41"
expect "a dependency table's version line" 1 "No nightly was built from"
git reset -q --hard HEAD~2
git tag -d nightly-build/0.1.41-nightly.20261201.6 > /dev/null
mkdir -p crates/new
printf '[package]\nname = "new"\nversion = "0.1.0"\n' > crates/new/Cargo.toml
git add -A
git commit -qm "chore(release): Agent Screen 0.1.41"
expect "a new crate" 1 "No nightly was built from"
git reset -q --hard HEAD^
expect "the release pull request itself" 0 "nightly=nightly-build/0.1.41-nightly.20261201.5"

# The same release, with the manifest diff or its filter failing: an error,
# never a pass on an unchecked diff.
shims="$(mktemp -d)"
real_git="$(command -v git)"
printf '#!/usr/bin/env bash\nif [[ "$1" == diff && "$2" == -U0 ]]; then exit 128; fi\nexec "%s" "$@"\n' "$real_git" > "$shims/git"
chmod +x "$shims/git"
PATH="$shims:$PATH" expect "a failing manifest diff" 1 "Could not compare"
clear_shims() { rm -f "$shims/git" "$shims/awk"; }
clear_shims
printf '#!/usr/bin/env bash\nexit 2\n' > "$shims/awk"
chmod +x "$shims/awk"
PATH="$shims:$PATH" expect "a failing diff filter" 1 "Could not compare"
clear_shims
# Only the version read fails, after printing a version, as a broken awk
# could: the diff filter still runs on the real awk.
real_awk="$(command -v awk)"
printf '#!/usr/bin/env bash\nfor a in "$@"; do [[ "$a" == *"^version"* ]] && { echo 0.1.41; exit 2; }; done\nexec "%s" "$@"\n' "$real_awk" > "$shims/awk"
chmod +x "$shims/awk"
PATH="$shims:$PATH" expect "a failing version read" 1 "Could not compare"
clear_shims
rmdir "$shims"

# No nightly at all.
git checkout -q "$squashed"
for t in $(git tag -l 'nightly-build/*'); do git tag -d "$t"; done > /dev/null
expect "no nightly tags" 1 "No nightly was built from"

exit "$failed"
