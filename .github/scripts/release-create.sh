#!/usr/bin/env bash
# Usage: release-create.sh <version> <asset directory> <target SHA> <notes file> [discussion category]
set -euo pipefail

version=${1:?missing version}
dir=${2:?missing asset directory}
target=${3:?missing commit}
notes=${4:?missing notes}
category=${5:-Announcements}
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-nightly\.[0-9]+\.[0-9]+)?$ && -s "$notes" ]]
tag="v$version"
if [[ "$version" == *-nightly.* ]]; then tag=nightly; fi
prefix="AgentScreen-$version"
dmg="$prefix.dmg"
packages=("$dmg")
if [[ "${MACOS_ONLY:-false}" != true ]]; then
  packages+=("$prefix-windows-x86_64-beta.zip" "$prefix-linux-x86_64.tar.gz" "$prefix-linux-x86_64.deb")
elif [[ "$tag" == nightly ]]; then
  echo "::error::Nightlies require all desktop packages." >&2
  exit 1
fi
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

fail() { echo "::error::$*" >&2; exit 1; }
verify() {
  local file=$1 name=${1##*/} hash
  [[ -s "$file" ]] || fail "Missing $name"
  hash=$(sha256sum < "$file" | cut -d' ' -f1)
  printf '%s  %s\n' "$hash" "$name" | cmp -s - "$file.sha256" || fail "Invalid $name.sha256"
}

files=()
for name in "${packages[@]}"; do
  verify "$dir/$name"
  files+=("$dir/$name" "$dir/$name.sha256")
done
feed="$dir/appcast.xml"
grep -Fq "/$dmg\"" "$feed" || fail "Feed does not reference $dmg"

lookup() {
  if gh release view "$tag" --json apiUrl,assets,isDraft,targetCommitish > "$work/release" 2> "$work/error"; then
    return 0
  fi
  grep -Eiq 'release not found|HTTP 404|404 Not Found' "$work/error" || {
    cat "$work/error" >&2
    fail "Could not confirm whether $tag exists"
  }
  return 1
}

create() {
  local args=(release create "$tag" "${files[@]}" "$feed" --target "$target" --notes-file "$notes")
  if [[ "$tag" == nightly ]]; then
    gh "${args[@]}" --title "Agent Screen Nightly ($version)" --prerelease --latest=false
    return
  fi
  args+=(--title "Agent Screen $version")
  if ! gh "${args[@]}" --discussion-category "$category" 2> "$work/create-error"; then
    cat "$work/create-error" >&2
    grep -Eq 'Resource not accessible by integration|HTTP 403|403 Forbidden' "$work/create-error" ||
      fail "Could not create $tag"
    if lookup; then fail "$tag already exists after failed creation. Retry this publish job."; fi
    echo "::warning::HTTP 403 linking $category. Retrying without a discussion."
    gh "${args[@]}"
  fi
}

download() {
  local destination=$1 file
  shift
  local args=(release download "$tag" --dir "$destination")
  for file in "$@"; do args+=(--pattern "${file##*/}"); done
  gh "${args[@]}"
}

exists=false
if lookup; then
  exists=true
  if [[ "$(jq -r .isDraft "$work/release")" == true ]]; then
    [[ "${MACOS_ONLY:-false}" != true ]] || fail "$tag is an unpublished draft"
    [[ "$tag" == nightly || "$(jq -r .targetCommitish "$work/release")" == "$target" ]] ||
      fail "Draft $tag targets another commit"
    # A tag can name a draft and a published release at once; the URL
    # names only the draft.
    gh api --method DELETE "$(jq -er .apiUrl "$work/release")"
    exists=false
  fi
fi
if [[ "$exists" == true ]]; then
  present=()
  missing=()
  for file in "${files[@]}" "$feed"; do
    asset=$(jq -r --arg name "${file##*/}" '.assets[] | select(.name == $name) | "\(.state) \(.apiUrl)"' "$work/release")
    case "$asset" in
      '') ;;
      # GitHub can keep an empty asset under the name of a failed upload.
      starter\ *) gh api --method DELETE "${asset#* }" ;;
      *) present+=("$file") ;;
    esac
  done
  prior="$work/prior"
  mkdir "$prior"
  if ((${#present[@]})); then download "$prior" "${present[@]}"; fi
  for file in "${present[@]}"; do
    [[ -s "$prior/${file##*/}" ]] || fail "Missing download for $file"
  done
  for name in "${packages[@]}"; do
    if [[ -f "$prior/$name" ]]; then
      if [[ ! -f "$prior/$name.sha256" ]]; then
        if [[ "$tag" == nightly ]]; then
          cp "$dir/$name.sha256" "$prior/"
        else
          (cd "$prior" && sha256sum "$name" > "$name.sha256")
        fi
        missing+=("$prior/$name.sha256")
      fi
      verify "$prior/$name"
    else
      missing+=("$dir/$name")
      if [[ -f "$prior/$name.sha256" ]]; then
        cmp -s "$prior/$name.sha256" "$dir/$name.sha256" || fail "Published $name.sha256 differs"
      else
        missing+=("$dir/$name.sha256")
      fi
    fi
  done
  if [[ "$tag" == nightly || ! -f "$prior/appcast.xml" ]]; then
    [[ ! -f "$prior/$dmg" ]] || cmp -s "$prior/$dmg" "$dir/$dmg" ||
      fail "Cannot attach this appcast to a different DMG. Retry the original publish job."
  else
    [[ -f "$prior/$dmg" ]] || fail "Cannot replace a missing DMG under an existing appcast"
    feed="$prior/appcast.xml"
  fi
  if [[ "$tag" == nightly ]]; then
    gh release edit nightly --prerelease --latest=false --notes-file "$notes"
  fi
  if ((${#missing[@]})); then gh release upload "$tag" "${missing[@]}"; fi
  if [[ "$tag" == nightly ]]; then
    gh release upload nightly "$feed" --clobber
  elif [[ ! -f "$prior/appcast.xml" ]]; then
    gh release upload "$tag" "$feed"
  fi
else
  [[ "${MACOS_ONLY:-false}" != true ]] || fail "Cannot create a macOS-only release"
  create
fi

check="$work/check"
download "$check" "${files[@]}" "$feed"
cmp "$check/appcast.xml" "$feed"
for name in "${packages[@]}"; do
  verify "$check/$name"
  expected="$dir/$name.sha256"
  if [[ -f "$work/prior/$name.sha256" ]]; then expected="$work/prior/$name.sha256"; fi
  cmp "$expected" "$check/$name.sha256"
done
if [[ "$tag" != nightly && -n "${GITHUB_OUTPUT:-}" ]]; then
  echo "dmg_sha=$(cut -d' ' -f1 "$check/$dmg.sha256")" >> "$GITHUB_OUTPUT"
fi
