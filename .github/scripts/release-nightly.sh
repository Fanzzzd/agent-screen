#!/usr/bin/env bash
# Picks the nightly the release pull request carries (ADR 0012, Promotion),
# so a release ships a soaked nightly's code while main keeps moving.
# prepare-release.yml runs knope on that nightly's commit, not on main's
# head: the `release` branch is the nightly plus knope's commit, which sets
# the version, writes CHANGELOG.md and deletes the changesets the nightly
# had. Squashed onto main, that commit leaves everything main gained since,
# changesets included, for the next release.
#
# The nightly is the newest `nightly-build/*` tag that
#   - is annotated, so its tagger date says when it published,
#   - points at a commit of origin's main, fetched afresh, with main's
#     version, so no release came after it; the checkout's HEAD does not
#     count, so a run from an older ref can't pick an older nightly,
#   - published at least SOAK_SECONDS (7200) ago, unless --skip-soak,
# when its commit has changesets.
#
# Prints, and writes to $GITHUB_OUTPUT when set:
#   update=true|false
#   commit=<sha>, nightly=<tag>   with update=true
# update=false when no nightly qualifies, or when origin's release branch
# already sits on that nightly or on a newer one of main's version, as
# after --skip-soak, and an open pull request has that branch's head. knope
# pushes the branch before it opens the pull request, so a run after a
# failed opening rebuilds it. --regenerate rebuilds it anyway. With
# update=true it checks the nightly's commit out, detached, for
# `knope prepare-release`.
#
# Usage: release-nightly.sh [--skip-soak] [--regenerate]
# Needs GITHUB_REPOSITORY and gh with a token that reads pull requests.
# SOAK_SECONDS and NOW (epoch seconds) are for tests.
set -euo pipefail

skip_soak=false
regenerate=false
for arg in "$@"; do
  case "$arg" in
    --skip-soak) skip_soak=true ;;
    --regenerate) regenerate=true ;;
    *)
      echo "usage: $0 [--skip-soak] [--regenerate]" >&2
      exit 2
      ;;
  esac
done
soak="${SOAK_SECONDS:-7200}"
now="${NOW:-$(date +%s)}"

git fetch -q --no-tags origin '+refs/heads/main:refs/remotes/origin/main'
status=0
git ls-remote --exit-code -q origin refs/heads/release > /dev/null || status=$?
case "$status" in
  0) git fetch -q --no-tags origin '+refs/heads/release:refs/remotes/origin/release' ;;
  2) git update-ref -d refs/remotes/origin/release ;;
  *)
    echo "::error::Could not read origin's release branch."
    exit 1
    ;;
esac
main="$(git rev-parse 'refs/remotes/origin/main^{commit}')"

out() {
  echo "$1"
  if [[ -n "${GITHUB_OUTPUT:-}" ]]; then echo "$1" >> "$GITHUB_OUTPUT"; fi
}

version_at() { # <commit>
  git show "$1:apps/macos/Cargo.toml" 2> /dev/null | awk -F'"' '/^version/ { print $2; exit }'
}

at() { # <epoch>
  date -u -d "@$1" '+%Y-%m-%d %H:%M UTC' 2> /dev/null || date -u -r "$1" '+%Y-%m-%d %H:%M UTC'
}

version="$(version_at "$main")"
[[ -n "$version" ]] || { echo "::error::no version in apps/macos/Cargo.toml at $main"; exit 1; }

# A nightly of main's code since the last release.
current() { # <commit>
  git merge-base --is-ancestor "$1" "$main" && [[ "$(version_at "$1")" == "$version" ]]
}

picked=""
picked_tag=""
fresh=""
while read -r tag type published commit; do
  if [[ "$type" != tag || -z "$published" || -z "$commit" ]]; then
    echo "Skipping $tag: not an annotated tag."
    continue
  fi
  if ! current "$commit"; then
    echo "Skipping $tag: not a nightly of main since $version."
    continue
  fi
  if [[ "$skip_soak" != true ]] && ((now - published < soak)); then
    [[ -n "$fresh" ]] || fresh="$tag, published $(((now - published) / 60)) minutes ago, soaks at $(at "$((published + soak))")"
    continue
  fi
  picked="$commit"
  picked_tag="$tag"
  break
done < <(git for-each-ref --sort=-taggerdate \
  --format='%(refname:short) %(objecttype) %(taggerdate:unix) %(*objectname)' refs/tags/nightly-build/)

if [[ -z "$picked" ]]; then
  echo "No nightly of main since $version has run $((soak / 3600)) h yet.${fresh:+ The newest is $fresh.}"
  out "update=false"
  exit 0
fi
echo "$picked_tag at $picked is the newest soaked nightly of main since $version."
[[ -n "$fresh" ]] && echo "The newer $fresh."

if ! git ls-tree --name-only "$picked" .changeset/ | grep -q '\.md$'; then
  echo "$picked_tag has no changesets: nothing to release."
  out "update=false"
  exit 0
fi

# Whether an open release pull request has the release branch's head.
pull_request_open() {
  local head heads
  head="$(git rev-parse 'refs/remotes/origin/release^{commit}')"
  heads="$(gh pr list --repo "$GITHUB_REPOSITORY" --head release --base main --state open \
    --json headRefOid --jq '.[].headRefOid')" || {
    echo "::error::Could not ask GitHub for the release pull request."
    exit 1
  }
  grep -qxF "$head" <<< "$heads"
}

base="$(git rev-parse -q --verify 'refs/remotes/origin/release^1^{commit}' || true)"
if [[ "$regenerate" != true && -n "$base" ]] && ! pull_request_open; then
  echo "No open pull request has the release branch's head; rebuilding it."
elif [[ "$regenerate" != true && -n "$base" ]]; then
  if [[ "$base" == "$picked" ]]; then
    echo "The release branch already sits on $picked_tag."
    out "update=false"
    exit 0
  fi
  # A newer nightly the branch carries, as --skip-soak leaves it, stays
  # until a newer one soaks.
  if git merge-base --is-ancestor "$picked" "$base" && current "$base" &&
    [[ -n "$(git for-each-ref --points-at "$base" refs/tags/nightly-build/)" ]]; then
    echo "The release branch sits on a newer nightly, at $base; keeping it."
    out "update=false"
    exit 0
  fi
fi

git checkout -q --detach "$picked"
out "update=true"
out "commit=$picked"
out "nightly=$picked_tag"
