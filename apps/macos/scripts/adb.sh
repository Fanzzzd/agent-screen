#!/usr/bin/env bash
# Fetch Android Platform Tools' `adb` binary and its NOTICE.txt into target/,
# checked against a pinned SHA-256 hash. Thins a universal Mach-O binary to
# the target architecture (override with AGENTSCREEN_ADB_ARCH, or set
# AGENTSCREEN_ADB_UNIVERSAL=1 to keep both slices). Prints the path of `adb`.
#
# Usage: scripts/adb.sh
set -euo pipefail

# Take versions from the stable channel (channel-0) of
# https://dl.google.com/android/repository/repository2-3.xml only.
# BUNDLED_ADB_VERSION in crates/model/src/phone/adb.rs names the same version;
# a test there fails when they differ.
version=37.0.3
sha256=df21339b9371fef9b19264404338dc686f59a88a1dce634b963da344909001d6

cd "$(dirname "$0")/.."
dir="$(cd ../.. && pwd)/target/adb-r$version"
file="$dir/adb"
notice="$dir/NOTICE.txt"
stamp="$dir/.stamp"
want_arch="${AGENTSCREEN_ADB_ARCH:-$(uname -m)}"
[[ "${AGENTSCREEN_ADB_UNIVERSAL:-0}" == 1 ]] && want_arch=universal

cache_valid() {
  [[ -x "$file" && -s "$file" && -f "$notice" && -s "$notice" && -f "$stamp" ]] || return 1
  local got_adb_sha got_notice_sha expected got_stamp
  got_adb_sha="$(shasum -a 256 "$file" | cut -d' ' -f1)" || return 1
  got_notice_sha="$(shasum -a 256 "$notice" | cut -d' ' -f1)" || return 1
  expected="$want_arch $sha256 $got_adb_sha $got_notice_sha"
  got_stamp="$(<"$stamp")" || return 1
  [[ "$got_stamp" == "$expected" ]]
}

if ! cache_valid; then
  tmp="$(mktemp -d)"
  stage=""
  trap 'rm -rf "$tmp" ${stage:+"$stage"}' EXIT
  zip="$tmp/platform-tools_r$version-darwin.zip"
  curl --http1.1 --retry 2 -fsSL -o "$zip" "https://dl.google.com/android/repository/platform-tools_r$version-darwin.zip"
  got="$(shasum -a 256 "$zip" | cut -d' ' -f1)"
  if [[ "$got" != "$sha256" ]]; then
    echo "error: platform-tools_r$version-darwin.zip is $got, expected $sha256" >&2
    exit 1
  fi
  unzip -q -o "$zip" platform-tools/adb platform-tools/NOTICE.txt -d "$tmp"
  raw_adb="$tmp/platform-tools/adb"
  mkdir -p "$dir"
  stage="$(mktemp -d "$dir/.stage.XXXXXX")"
  if [[ "$want_arch" == universal ]]; then
    cp "$raw_adb" "$stage/adb"
  else
    archs="$(lipo -archs "$raw_adb")"
    if [[ "$archs" == "$want_arch" ]]; then
      cp "$raw_adb" "$stage/adb"
    elif [[ " $archs " == *" $want_arch "* ]]; then
      lipo "$raw_adb" -thin "$want_arch" -output "$stage/adb"
    else
      echo "error: platform-tools adb has architectures '$archs', expected '$want_arch'" >&2
      exit 1
    fi
  fi
  chmod 755 "$stage/adb"
  cp "$tmp/platform-tools/NOTICE.txt" "$stage/NOTICE.txt"
  adb_sha="$(shasum -a 256 "$stage/adb" | cut -d' ' -f1)"
  notice_sha="$(shasum -a 256 "$stage/NOTICE.txt" | cut -d' ' -f1)"
  printf '%s %s %s %s\n' "$want_arch" "$sha256" "$adb_sha" "$notice_sha" >"$stage/.stamp"
  mv -f "$stage/adb" "$file"
  mv -f "$stage/NOTICE.txt" "$notice"
  mv -f "$stage/.stamp" "$stamp"
  rm -rf "$stage" "$dir/.arch"
  stage=""
fi
if [[ ! -x "$file" || ! -s "$file" || ! -f "$notice" || ! -s "$notice" ]]; then
  echo "error: cached adb payload at $dir is missing or empty" >&2
  exit 1
fi
echo "$file"
