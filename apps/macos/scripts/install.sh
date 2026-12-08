#!/usr/bin/env bash
# Build a release Agent Screen.app and install it in /Applications, then run it.
#
# Usage: scripts/install.sh
#
# The installed copy is the one to use day to day: debug builds in
# target/ don't overwrite it. It keeps the Screen Recording and
# Accessibility grants, which follow the bundle id and signature. A running
# Agent Screen quits first: they share the control socket.
set -euo pipefail

cd "$(dirname "$0")/.."

# Quitting ends every Agent Display, and with it whatever an agent is doing
# there. Refuse while any is open, unless told otherwise.
open_displays="$(swift -e '
import CoreGraphics
var ids = [CGDirectDisplayID](repeating: 0, count: 32); var n: UInt32 = 0
CGGetOnlineDisplayList(32, &ids, &n)
print(ids.prefix(Int(n)).filter { CGDisplayVendorNumber($0) == 0x5353 }.count)' 2>/dev/null || echo unknown)"
if [[ "$open_displays" != 0 && "${AGENTSCREEN_FORCE_INSTALL:-}" != 1 ]]; then
  echo "error: $open_displays Agent Display(s) open; installing would end them. Retry when none is open, or set AGENTSCREEN_FORCE_INSTALL=1. (unknown: swift, from the Command Line Tools, couldn't count them)" >&2
  exit 1
fi
[[ "$open_displays" != 0 ]] && echo "ending $open_displays Agent Display(s)"

scripts/bundle.sh release >/dev/null
built="$(cd ../.. && pwd)/target/Agent Screen.app"
installed="/Applications/Agent Screen.app"

# A normal quit hands each display's windows back; a kill leaves them to
# macOS, which moves them onto the user's screen.
# The installed copy quits for the install first, so YOLO that is on comes
# back once when the new copy starts (ADR 0037); a copy from before that
# command quits through AppleScript.
for app in "$installed" "$built"; do
  # Telling an app that isn't running to quit would launch it first.
  if pgrep -f "$app/Contents/MacOS/AgentScreen" >/dev/null; then
    if [[ "$app" == "$installed" ]] &&
      env -u AGENTSCREEN_INSTANCE "$app/Contents/MacOS/AgentScreen" quit --for-install >/dev/null 2>&1; then
      continue
    fi
    osascript -e "tell application \"$app\" to quit" >/dev/null 2>&1 || true
  fi
done
for _ in $(seq 1 20); do
  pgrep -f "Agent Screen.app/Contents/MacOS/AgentScreen$" >/dev/null || break
  sleep 0.25
done
# Never replace the bundle under a copy that is still running.
if pgrep -f "^$installed/Contents/MacOS/AgentScreen$" >/dev/null; then
  echo "error: $installed is still running 5 s after it was asked to quit; quit it from the menu bar and retry." >&2
  exit 1
fi

rm -rf "$installed"
ditto "$built" "$installed"
open "$installed"
echo "$installed"
