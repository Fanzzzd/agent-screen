#!/usr/bin/env bash
# Whether an unforced nightly may publish now (ADR 0012, Channels): at
# least 3 hours after the last one. nightly.yml's decide job asks before
# it builds, and its publish job asks again under the publish lock, since
# a forced run may have published in between.
#
# Usage: nightly-gap.sh <nightly release JSON> [<now epoch>]
# The JSON is GitHub's release tagged `nightly`, or an empty file when
# there is none. Exits 0 when the nightly may publish; 1, saying why, when
# it waits.
set -euo pipefail

json="$1"
now="${2:-$(date -u +%s)}"
gap=$((3 * 3600))

[[ -s "$json" ]] || exit 0
# Each nightly uploads its DMG anew; release.yml's refresh-nightly
# touches only appcast.xml.
last_at="$(jq -r '[.assets[]? | select(.name | test("^AgentScreen-.*\\.dmg$")) | .created_at] | max // ""' "$json")"
[[ -n "$last_at" ]] || exit 0
at="$(date -u -d "$last_at" +%s 2> /dev/null || date -u -j -f '%Y-%m-%dT%H:%M:%SZ' "$last_at" +%s)"
age=$((now - at))
if ((age < gap)); then
  echo "The last nightly published $((age / 60)) minutes ago; the next waits until 3 hours have passed."
  exit 1
fi
