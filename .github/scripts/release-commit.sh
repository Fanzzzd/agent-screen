#!/usr/bin/env bash
# Finds the commit a release builds and tags (ADR 0012, Promotion). The
# release pull request is a nightly plus knope's release commit
# (release-nightly.sh), squashed onto a main that has usually moved on
# since that nightly. The squash on main carries the new version, but the
# code to ship is the pull request's head: the nightly's code with only the
# version, CHANGELOG.md and changesets changed. check-promoted.sh then
# checks that head, and the publish job tags v<version> on it.
#
# Walks main's first parents from <head> back to the commit that set the
# version, asks GitHub for the pull request merged as it, and fetches that
# pull request's head, which refs/pull/<n>/head keeps after the release
# branch is deleted. A version set without a pull request releases main's
# commit itself.
#
# When v<version> is already tagged, as when a release failed partway, it
# builds the tagged commit again, once its manifest has that version.
#
# Prints, and writes to $GITHUB_OUTPUT when set:
#   commit=<sha>   the commit to build and tag
#   ref=<ref>      what actions/checkout fetches it by
#   promote=true   check-promoted.sh must pass on the commit first; false
#                  only when the GitHub release of the tag exists, so the
#                  run finishes what already shipped
#
# Usage: release-commit.sh [<head>]
# Needs GITHUB_REPOSITORY and gh with a token that reads pull requests.
set -euo pipefail

head="$(git rev-parse "${1:-HEAD}^{commit}")"
manifest=apps/macos/Cargo.toml

out() {
  echo "$1"
  if [[ -n "${GITHUB_OUTPUT:-}" ]]; then echo "$1" >> "$GITHUB_OUTPUT"; fi
}

version_at() { # <commit>
  git show "$1:$manifest" 2> /dev/null | awk -F'"' '/^version/ { print $2; exit }'
}

version="$(version_at "$head")"
[[ -n "$version" ]] || { echo "::error::no version in $manifest at $head"; exit 1; }

tagged="$(git rev-parse -q --verify "refs/tags/v$version^{commit}" || true)"
if [[ -n "$tagged" ]]; then
  if [[ "$(version_at "$tagged")" != "$version" ]]; then
    echo "::error::v$version is tagged at $tagged, whose version is $(version_at "$tagged"). Not releasing it."
    exit 1
  fi
  promote=false
  if ! answer="$(gh api "repos/$GITHUB_REPOSITORY/releases/tags/v$version" --jq .id 2>&1)"; then
    if [[ "$answer" != *"HTTP 404"* ]]; then
      echo "::error::Could not ask GitHub whether v$version is released: $answer"
      exit 1
    fi
    promote=true
  else
    mode="$("$(dirname "$0")/check-packagers.sh" "$tagged" --existing-release)"
    out "$mode"
  fi
  echo "v$version is already tagged, at $tagged."
  out "commit=$tagged"
  out "ref=refs/tags/v$version"
  out "promote=$promote"
  exit 0
fi

bumped_in=""
for commit in $(git rev-list --first-parent --max-count=500 "$head"); do
  parent="$(git rev-parse -q --verify "$commit^1" || true)"
  if [[ -z "$parent" || "$(version_at "$parent")" != "$version" ]]; then
    bumped_in="$commit"
    break
  fi
done
[[ -n "$bumped_in" ]] || { echo "::error::Could not find the commit that set $version on main."; exit 1; }

pulls="$(gh api "repos/$GITHUB_REPOSITORY/commits/$bumped_in/pulls" \
  --jq '.[] | select(.merged_at != null and .base.ref == "main") | "\(.number) \(.head.sha)"')" || {
  echo "::error::Could not ask GitHub which pull request $bumped_in merged. Not guessing what to release."
  exit 1
}
read -r number sha <<< "$pulls" || true

if [[ -z "${number:-}" ]]; then
  echo "::notice::$version came to main in $bumped_in without a pull request; releasing that commit."
  out "commit=$bumped_in"
  out "ref=$bumped_in"
  out "promote=true"
  exit 0
fi

ref="refs/pull/$number/head"
git fetch -q --no-tags origin "$ref" || {
  echo "::error::Could not fetch $ref, the head of #$number."
  exit 1
}
fetched="$(git rev-parse 'FETCH_HEAD^{commit}')"
if [[ "$fetched" != "$sha" ]]; then
  echo "::error::$ref is $fetched, but GitHub says #$number merged $sha."
  exit 1
fi
if [[ "$(version_at "$sha")" != "$version" ]]; then
  echo "::error::#$number's head $sha has version $(version_at "$sha"), not $version."
  exit 1
fi
echo "$version came to main in $bumped_in from #$number, whose head is $sha."
out "commit=$sha"
out "ref=$ref"
out "promote=true"
