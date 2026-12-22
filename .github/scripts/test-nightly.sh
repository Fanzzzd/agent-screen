#!/usr/bin/env bash
# Tests what nightly.yml relies on without a Mac or a key: the nightly
# version (nightly-version.sh), the Nightly feed, which names the
# nightly and the latest release (apps/macos/scripts/appcast.sh), and the
# 3-hour gap between nightlies (nightly-gap.sh).
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
version_sh="$root/.github/scripts/nightly-version.sh"
appcast_sh="$root/apps/macos/scripts/appcast.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
failed=0
ok() { echo "ok $1"; }
fail() {
  echo "FAIL $1"
  failed=1
}
expect() { # name, want, got
  if [[ "$2" == "$3" ]]; then ok "$1"; else fail "$1: want '$2', got '$3'"; fi
}

# The same cases as agent_screen_model::update's tests.
expect "next patch, date, run" 0.1.50-nightly.20261204.1 "$("$version_sh" 0.1.49 20261204 1)"
expect "patch past 9" 1.9.10-nightly.20270101.42 "$("$version_sh" 1.9.9 20270101 42)"
expect "Sparkle's form has no dash" 0.1.50.nightly.20261204.1 "$("$version_sh" --sparkle 0.1.49 20261204 1)"
for bad in 0.1 0.1.49.1 0.1.x v0.1.49 0.1.49-rc1 01.1.49 ""; do
  if "$version_sh" "$bad" 20261204 1 >/dev/null 2>&1; then fail "rejects version '$bad'"; else ok "rejects version '$bad'"; fi
done
for bad in 2026124 2026-12-04 20261304 20261200 abcdefgh; do
  if "$version_sh" 0.1.49 "$bad" 1 >/dev/null 2>&1; then fail "rejects date '$bad'"; else ok "rejects date '$bad'"; fi
done
for bad in 0 -1 x ""; do
  if "$version_sh" 0.1.49 20261204 "$bad" >/dev/null 2>&1; then fail "rejects run '$bad'"; else ok "rejects run '$bad'"; fi
done

# A release's appcast.xml, as release.sh writes it.
"$appcast_sh" 0.1.49 0.1.49 15.0 \
  https://github.com/o/r/releases/tag/v0.1.49 \
  https://github.com/o/r/releases/download/v0.1.49/AgentScreen-0.1.49.dmg \
  'sparkle:edSignature="STABLESIG" length="100"' >"$work/stable.xml"
nightly() {
  "$appcast_sh" 0.1.50-nightly.20261204.1 0.1.50.nightly.20261204.1 15.0 \
    https://github.com/o/r/releases/tag/nightly \
    https://github.com/o/r/releases/download/nightly/AgentScreen-0.1.50-nightly.20261204.1.dmg \
    'sparkle:edSignature="NIGHTLYSIG" length="200"' "$@"
}
# Each feed's items as "version url signature" lines, from an XML parser.
items() {
  python3 -I - "$1" <<'PY'
import sys, xml.etree.ElementTree as ET
ns = {"sparkle": "http://www.andymatuschak.org/xml-namespaces/sparkle"}
s = "{http://www.andymatuschak.org/xml-namespaces/sparkle}"
for item in ET.parse(sys.argv[1]).getroot().find("channel").findall("item"):
    e = item.find("enclosure")
    print(item.find("sparkle:version", ns).text, item.find("sparkle:shortVersionString", ns).text,
          e.get("url"), e.get(s + "edSignature"), e.get("length"))
PY
}

nightly "$work/stable.xml" >"$work/merged.xml"
expect "the Nightly feed names the nightly, then the release" \
  "0.1.50.nightly.20261204.1 0.1.50-nightly.20261204.1 https://github.com/o/r/releases/download/nightly/AgentScreen-0.1.50-nightly.20261204.1.dmg NIGHTLYSIG 200
0.1.49 0.1.49 https://github.com/o/r/releases/download/v0.1.49/AgentScreen-0.1.49.dmg STABLESIG 100" \
  "$(items "$work/merged.xml")"

nightly >"$work/alone.xml"
expect "without the release's feed, the nightly alone" 1 "$(items "$work/alone.xml" | wc -l | tr -d ' ')"
: >"$work/empty.xml"
nightly "$work/empty.xml" >"$work/e.xml"
expect "an empty release feed adds nothing" 1 "$(items "$work/e.xml" | wc -l | tr -d ' ')"
nightly "$work/missing.xml" >"$work/m.xml"
expect "a missing release feed adds nothing" 1 "$(items "$work/m.xml" | wc -l | tr -d ' ')"
printf '<html>Not Found</html>\n' >"$work/html.xml"
nightly "$work/html.xml" >"$work/h.xml"
expect "a page that is no feed adds nothing" 1 "$(items "$work/h.xml" | wc -l | tr -d ' ')"
# A cut-off download: the <item> never closes.
head -n 8 "$work/stable.xml" >"$work/cut.xml"
nightly "$work/cut.xml" >"$work/c.xml"
expect "a cut-off release feed adds nothing" 1 "$(items "$work/c.xml" | wc -l | tr -d ' ')"
# A feed with two releases: only the newest, the first, comes over.
sed -n '1,/<\/item>/p' "$work/stable.xml" >"$work/two.xml"
sed -n '/<item>/,$p' "$work/stable.xml" | sed 's/0\.1\.49/0.1.48/g' >>"$work/two.xml"
nightly "$work/two.xml" >"$work/t.xml"
expect "only the latest release comes over" "0.1.49" "$(items "$work/t.xml" | sed -n 2p | cut -d' ' -f1)"

if "$appcast_sh" 0.1.50-nightly.1 0.1.50.nightly.1 15.0 \
  "https://example.com/notes?a=1&b=<b>&q=\"'\\x" \
  "https://example.com/AgentScreen.dmg?x=1&tag=<b>&q=\"'\\y" \
  'sparkle:edSignature="SIG" length="123"' >"$work/escaped.xml"; then
  expect "XML-escapes &, <, >, quotes and backslashes in URLs" \
    "0.1.50.nightly.1 0.1.50-nightly.1 https://example.com/AgentScreen.dmg?x=1&tag=<b>&q=\"'\\y SIG 123" \
    "$(items "$work/escaped.xml")"
else
  fail "XML-escapes &, <, >, quotes and backslashes in URLs"
fi

# Merging a newly published release (0.1.50) into an existing Nightly feed
# keeps the nightly item and replaces the older release (0.1.49) with 0.1.50.
"$appcast_sh" 0.1.50 0.1.50 15.0 \
  https://github.com/o/r/releases/tag/v0.1.50 \
  https://github.com/o/r/releases/download/v0.1.50/AgentScreen-0.1.50.dmg \
  'sparkle:edSignature="NEWSTABLE" length="300"' >"$work/stable-next.xml"
"$appcast_sh" --merge-stable "$work/merged.xml" "$work/stable-next.xml" >"$work/refreshed.xml"
expect "refreshing the Nightly feed swaps in the newly published release" \
  "0.1.50.nightly.20261204.1 0.1.50-nightly.20261204.1 https://github.com/o/r/releases/download/nightly/AgentScreen-0.1.50-nightly.20261204.1.dmg NIGHTLYSIG 200
0.1.50 0.1.50 https://github.com/o/r/releases/download/v0.1.50/AgentScreen-0.1.50.dmg NEWSTABLE 300" \
  "$(items "$work/refreshed.xml")"

if "$appcast_sh" 0.1.50-nightly.1 0.1.50-nightly.1 15.0 n u 's' >/dev/null 2>&1; then
  fail "refuses a sparkle:version with a dash"
else
  ok "refuses a sparkle:version with a dash"
fi

for script in "$root/apps/macos/scripts/release.sh" "$root/apps/macos/scripts/bundle.sh" \
  "$appcast_sh" "$version_sh" "$root/apps/macos/scripts/check-sparkle-order.sh" "$root/.github/scripts/nightly-gap.sh"; do
  if bash -n "$script"; then ok "bash -n ${script#"$root"/}"; else fail "bash -n ${script#"$root"/}"; fi
done

# The 3-hour gap between unforced nightlies (nightly-gap.sh), read from
# the `nightly` release as GitHub's API returns it.
gap_sh="$root/.github/scripts/nightly-gap.sh"
now=1765800000 # 2025-12-15T12:00:00Z
release_json() { # DMG created_at
  printf '{"body":"x","assets":[{"name":"appcast.xml","created_at":"2025-12-15T11:59:00Z"},{"name":"AgentScreen-0.1.50-nightly.20251215.3.dmg","created_at":"%s"}]}' "$1" >"$work/release.json"
}
gap() { if "$gap_sh" "$work/release.json" "$now" >/dev/null; then echo publish; else echo wait; fi; }
: >"$work/release.json"
expect "no nightly release yet: publish" publish "$(gap)"
release_json 2025-12-15T08:59:59Z
expect "3 hours and a second after the last DMG: publish" publish "$(gap)"
release_json 2025-12-15T09:00:00Z
expect "exactly 3 hours: publish" publish "$(gap)"
release_json 2025-12-15T09:00:01Z
expect "a second short of 3 hours: wait" wait "$(gap)"
release_json 2025-12-15T11:00:00Z
expect "an hour after: wait, though appcast.xml is newer" wait "$(gap)"
printf '{"body":"x","assets":[{"name":"appcast.xml","created_at":"2025-12-15T11:59:00Z"}]}' >"$work/release.json"
expect "a release with no DMG: publish" publish "$(gap)"

old=AgentScreen-0.1.50-nightly.20261204.9
for ext in .dmg -windows-x86_64-preview.zip -linux-x86_64.tar.gz -linux-x86_64.deb; do
  expired=$(printf '%s\n' "$old$ext" "$old$ext.sha256" "$old$ext.asc" appcast.xml \
    "AgentScreen-0.1.50$ext" "${old%.*}.10$ext" "${old%.*}.11$ext.sha256" |
    "$root/.github/scripts/nightly-expired.sh" 0.1.50-nightly.20261204.10)
  expect "expire only older $ext and its checksum" "$(printf '%s\n' "$old$ext" "$old$ext.sha256")" "$expired"
  # A rerun after midnight UTC keeps the run number and changes the date.
  expired=$(printf '%s\n' "$old$ext" "$old$ext.sha256" "${old/20261204/20261205}$ext" |
    "$root/.github/scripts/nightly-expired.sh" 0.1.50-nightly.20261205.9)
  expect "expire an earlier attempt's $ext of the same run" "$(printf '%s\n' "$old$ext" "$old$ext.sha256")" "$expired"
done

if ((failed)); then
  echo "test-nightly: failed"
  exit 1
fi
echo "test-nightly: all passed"
