#!/usr/bin/env bash
# Prints the update feed Sparkle reads (ADR 0012): one <item> for the DMG
# just built, then, for a Nightly feed, the latest release's <item> from
# that release's appcast.xml. A Nightly user then updates to the next
# release the moment it ships, since it ranks above every nightly of it.
#
# Usage:
#   scripts/appcast.sh <version> <sparkle version> <minimum macOS> \
#     <release notes URL> <DMG URL> <signature attributes> [<release appcast>]
#   scripts/appcast.sh --merge-stable <nightly appcast> <release appcast>
#
# <signature attributes> is what sign_update prints:
# sparkle:edSignature="..." length="...". A missing, empty or unreadable
# release appcast adds nothing: the feed still offers the nightly.
set -euo pipefail

xml_escape() {
  # Avoid Bash 5.2 patsub_replacement (& expands to the match) and awk
  # gsub's own & handling by scanning characters from the environment.
  XML_IN="$1" awk 'BEGIN {
    s = ENVIRON["XML_IN"]
    out = ""
    n = length(s)
    for (i = 1; i <= n; i++) {
      c = substr(s, i, 1)
      if (c == "&") out = out "&amp;"
      else if (c == "<") out = out "&lt;"
      else if (c == ">") out = out "&gt;"
      else if (c == "\"") out = out "&quot;"
      else if (c == "\047") out = out "&apos;"
      else out = out c
    }
    printf "%s", out
  }'
}

extract_first_item() {
  local file="$1"
  [[ -n "$file" && -s "$file" ]] || return 0
  awk '
    !done && /^[[:space:]]*<item>[[:space:]]*$/ { inside = 1; buf = "" }
    inside { buf = buf $0 "\n"; if ($0 ~ /<enclosure /) enclosure = 1 }
    inside && /^[[:space:]]*<\/item>[[:space:]]*$/ {
      inside = 0
      if (enclosure && !done) { printf "%s", buf; done = 1 }
    }
  ' "$file"
}

if [[ "${1:-}" == "--merge-stable" ]]; then
  if (($# != 3)); then
    echo "usage: $0 --merge-stable <nightly appcast> <release appcast>" >&2
    exit 2
  fi
  nightly_feed="$2"
  stable_feed="$3"
  nightly_item="$(extract_first_item "$nightly_feed")"
  stable_item="$(extract_first_item "$stable_feed")"
  if [[ -z "$stable_item" ]]; then
    echo "error: release appcast '$stable_feed' has no valid <item>" >&2
    exit 1
  fi
  cat <<APPCAST
<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle">
  <channel>
    <title>Agent Screen</title>
APPCAST
  if [[ -n "$nightly_item" && "$nightly_item" == *nightly.* ]]; then
    printf '%s\n' "$nightly_item"
  fi
  printf '%s\n' "$stable_item"
  cat <<APPCAST
  </channel>
</rss>
APPCAST
  exit 0
fi

if (($# < 6 || $# > 7)); then
  echo "usage: $0 <version> <sparkle version> <minimum macOS> <notes URL> <DMG URL> <signature> [<release appcast>]" >&2
  exit 2
fi
version="$1" sparkle_version="$2" minimum="$3" notes="$4" url="$5" signature="$6"
stable="${7:-}"
# Sparkle ignores everything from a '-' on: a dash here would rank every
# nightly equal to its release.
if [[ "$sparkle_version" == *-* ]]; then
  echo "error: sparkle:version '$sparkle_version' has a '-', which Sparkle ignores the rest from" >&2
  exit 1
fi

version_xml="$(xml_escape "$version")"
sparkle_xml="$(xml_escape "$sparkle_version")"
minimum_xml="$(xml_escape "$minimum")"
notes_xml="$(xml_escape "$notes")"
url_xml="$(xml_escape "$url")"

cat <<APPCAST
<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle">
  <channel>
    <title>Agent Screen</title>
    <item>
      <title>Agent Screen $version_xml</title>
      <pubDate>$(LC_ALL=C date -u '+%a, %d %b %Y %H:%M:%S +0000')</pubDate>
      <sparkle:version>$sparkle_xml</sparkle:version>
      <sparkle:shortVersionString>$version_xml</sparkle:shortVersionString>
      <sparkle:minimumSystemVersion>$minimum_xml</sparkle:minimumSystemVersion>
      <sparkle:releaseNotesLink>$notes_xml</sparkle:releaseNotesLink>
      <enclosure url="$url_xml" $signature type="application/octet-stream"/>
    </item>
APPCAST
# The release's first <item>, as this script wrote it there, only when
# it is whole: an <item> line, an enclosure, then </item>.
extract_first_item "$stable"
cat <<APPCAST
  </channel>
</rss>
APPCAST
