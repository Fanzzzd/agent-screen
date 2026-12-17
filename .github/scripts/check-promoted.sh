#!/usr/bin/env bash
# Checks that a release ships only code that ran as a Nightly first
# (ADR 0012, Promotion). The release commit passes when some `nightly-build/*`
# tag points at a commit that differs from it only in what knope's release
# pull request writes, and that nightly was published long enough ago:
#   - `version = "..."` lines of apps/macos/Cargo.toml, crates/*/Cargo.toml
#     and Cargo.lock that move apps/macos/Cargo.toml's version from the
#     nightly's to the release's
#   - CHANGELOG.md and .changeset/
# nightly.yml pushes `nightly-build/<version>` as an annotated tag when it
# publishes; the tagger date is the publish time.
#
# Prints, and writes to $GITHUB_OUTPUT when set:
#   nightly=<tag>         the nightly the commit is promoted from
#   published=<epoch>     when that nightly was published
# Exits 1, with an ::error:: line, when no nightly matches or the newest
# match is younger than the soak.
#
# Usage: check-promoted.sh [--skip-soak] [<commit>]
# --skip-soak still needs the nightly, not its age: for a security fix.
# SOAK_SECONDS (default 7200) and NOW (epoch seconds) are for tests.
set -euo pipefail

skip_soak=false
if [[ "${1:-}" == --skip-soak ]]; then
  skip_soak=true
  shift
fi
target="$(git rev-parse "${1:-HEAD}^{commit}")"
soak="${SOAK_SECONDS:-7200}"
now="${NOW:-$(date +%s)}"

out() {
  echo "$1"
  if [[ -n "${GITHUB_OUTPUT:-}" ]]; then echo "$1" >> "$GITHUB_OUTPUT"; fi
}

# The files a release pull request may change, as pathspecs.
release_paths=(
  apps/macos/Cargo.toml
  ':(glob)crates/*/Cargo.toml'
  Cargo.lock
  CHANGELOG.md
  .changeset
)
# Of those, the files where only version lines may change.
version_paths=(apps/macos/Cargo.toml ':(glob)crates/*/Cargo.toml' Cargo.lock)

# Whether <commit> differs from the target only as a release does: 0 when
# it does, 1 when it doesn't, 2 when git or the filter failed, which the
# caller treats as an error, never as a match.
promotable() {
  local excludes=() path status=0
  for path in "${release_paths[@]}"; do
    if [[ "$path" == ':(glob)'* ]]; then
      excludes+=(":(exclude,glob)${path#:(glob)}")
    else
      excludes+=(":(exclude)$path")
    fi
  done
  git diff --quiet --no-renames "$1" "$target" -- . "${excludes[@]}" || status=$?
  case "$status" in
    0) ;;
    1) return 1 ;;
    *) return 2 ;;
  esac
  # Every changed line in the manifests and the lockfile moves the app's
  # version from the nightly's to the release's, as knope does.
  local diff changed old new
  diff="$(git diff -U0 --no-renames "$1" "$target" -- "${version_paths[@]}")" || return 2
  # awk exits 0 with no lines printed, so an empty result means no change.
  changed="$(printf '%s\n' "$diff" | awk '
    /^(--- a\/|\+\+\+ b\/|--- \/dev\/null|\+\+\+ \/dev\/null)/ { next }
    /^[-+]/ { print }
  ')" || return 2
  [[ -n "$changed" ]] || return 0
  old="$(version_at "$1")" || return 2
  new="$(version_at "$target")" || return 2
  [[ -n "$old" && -n "$new" ]] || return 1
  # grep -v: 1 when every line is a version move, 0 when one isn't.
  status=0
  printf '%s\n' "$changed" | grep -qvxF -e "-version = \"$old\"" -e "+version = \"$new\"" || status=$?
  case "$status" in
    1) return 0 ;;
    0) return 1 ;;
    *) return 2 ;;
  esac
}

version_at() { # <commit>
  git show "$1:apps/macos/Cargo.toml" 2> /dev/null | awk -F'"' '/^version/ { print $2; exit }'
}

# Newest published first. A lightweight tag says nothing of when it was
# published, so only annotated ones count.
matched=""
matched_at=""
newest=""
while read -r tag type published commit; do
  if [[ "$type" != tag || -z "$published" || -z "$commit" ]]; then
    echo "Skipping $tag: not an annotated tag."
    continue
  fi
  [[ -n "$newest" ]] || newest="$tag"
  status=0
  promotable "$commit" || status=$?
  if ((status == 2)); then
    echo "::error::Could not compare $target with $tag ($commit). Not releasing on an unchecked diff."
    exit 1
  fi
  ((status == 0)) || continue
  if ((now - published >= soak)); then
    out "nightly=$tag"
    out "published=$published"
    echo "$target is $tag, published $(((now - published) / 60)) minutes ago."
    exit 0
  fi
  # Remember the oldest match: it is the first to soak.
  matched="$tag"
  matched_at="$published"
done < <(git for-each-ref --sort=-taggerdate \
  --format='%(refname:short) %(objecttype) %(taggerdate:unix) %(*objectname)' refs/tags/nightly-build/)

if [[ -n "$matched" ]]; then
  if [[ "$skip_soak" == true ]]; then
    out "nightly=$matched"
    out "published=$matched_at"
    echo "::warning::$target is $matched, published $(((now - matched_at) / 60)) minutes ago. Releasing without the soak (skip_soak)."
    exit 0
  fi
  ready="$(date -u -d "@$((matched_at + soak))" '+%Y-%m-%d %H:%M UTC' 2> /dev/null ||
    date -u -r "$((matched_at + soak))" '+%Y-%m-%d %H:%M UTC')"
  echo "::error::$target is $matched, published $(((now - matched_at) / 60)) minutes ago. A release waits until it has run $((soak / 3600)) h as a nightly, at $ready. Re-run this job then."
  exit 1
fi

echo "::error::No nightly was built from $target's code. Wait for the next nightly of main, or run Nightly from the Actions tab with \"force\", then re-run this job once it has run $((soak / 3600)) h."
if [[ -n "$newest" ]]; then
  echo "The newest nightly, $newest, differs in:"
  git diff --name-only --no-renames "$newest" "$target" | head -n 20
fi
exit 1
