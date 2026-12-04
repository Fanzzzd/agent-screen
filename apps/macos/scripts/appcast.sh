#!/usr/bin/env bash
# Prints the update feed Sparkle reads (ADR 0012): one <item> for the DMG
# just built, then, for a Nightly feed, the latest release's <item> from
# that release's appcast.xml. A Nightly user then updates to the next
# release the moment it ships, since it ranks above every nightly of it.
#
# Usage: scripts/appcast.sh <version> <sparkle version> <minimum macOS> \
#          <release notes URL> <DMG URL> <signature attributes> [<release appcast>]
#
# <signature attributes> is what sign_update prints:
# sparkle:edSignature="..." length="...". A missing, empty or unreadable
# release appcast adds nothing: the feed still offers the nightly.
set -euo pipefail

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

cat <<APPCAST
<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle">
  <channel>
    <title>Agent Screen</title>
    <item>
      <title>Agent Screen $version</title>
      <pubDate>$(LC_ALL=C date -u '+%a, %d %b %Y %H:%M:%S +0000')</pubDate>
      <sparkle:version>$sparkle_version</sparkle:version>
      <sparkle:shortVersionString>$version</sparkle:shortVersionString>
      <sparkle:minimumSystemVersion>$minimum</sparkle:minimumSystemVersion>
      <sparkle:releaseNotesLink>$notes</sparkle:releaseNotesLink>
      <enclosure url="$url" $signature type="application/octet-stream"/>
    </item>
APPCAST
# The release's first <item>, as this script wrote it there, only when
# it is whole: an <item> line, an enclosure, then </item>.
if [[ -n "$stable" && -s "$stable" ]]; then
  awk '
    !done && /^[[:space:]]*<item>[[:space:]]*$/ { inside = 1; buf = "" }
    inside { buf = buf $0 "\n"; if ($0 ~ /<enclosure /) enclosure = 1 }
    inside && /^[[:space:]]*<\/item>[[:space:]]*$/ {
      inside = 0
      if (enclosure && !done) { printf "%s", buf; done = 1 }
    }
  ' "$stable"
fi
cat <<APPCAST
  </channel>
</rss>
APPCAST
