#!/usr/bin/env bash
# Build a release Agent Screen.app and install it in /Applications, then run
# and verify it.
#
# Usage: scripts/install.sh
#
# The installed copy is the one to use day to day: debug builds in
# target/ don't overwrite it. It keeps the Screen Recording and
# Accessibility grants, which follow the bundle id and signature. A running
# Agent Screen quits first: they share the control socket.
#
# Environment flags:
# - AGENTSCREEN_LOCAL_INSTALL=1 (default): disables Sparkle automatic checks
#   and updates in the installed bundle's Info.plist and omits Sparkle.framework
#   so a local build is never silently overwritten by a published release.
#   Set AGENTSCREEN_LOCAL_INSTALL=0 to keep Sparkle enabled.
# - AGENTSCREEN_SIGN_IDENTITY: explicit code-signing identity. Refuses ad-hoc
#   signing unless AGENTSCREEN_ALLOW_ADHOC=1 is explicitly set.
# - AGENTSCREEN_FORCE_INSTALL=1: proceed even while Agent Displays are open.
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT="$(cd ../.. && pwd)"

local_install="${AGENTSCREEN_LOCAL_INSTALL:-1}"
case "$local_install" in
  0|1) ;;
  *)
    echo "error: AGENTSCREEN_LOCAL_INSTALL must be 0 or 1, not '$local_install'" >&2
    exit 1
    ;;
esac

# Quitting ends every Agent Display, and with it whatever an agent is doing
# there. Refuse while any is open, unless told otherwise.
# shellcheck disable=SC2016
if open_displays="$(swift -e '
import CoreGraphics
var ids = [CGDirectDisplayID](repeating: 0, count: 32); var n: UInt32 = 0
CGGetOnlineDisplayList(32, &ids, &n)
print(ids.prefix(Int(n)).filter { CGDisplayVendorNumber($0) == 0x5353 }.count)')"; then
  :
else
  open_displays="unknown"
fi
if [[ "$open_displays" != 0 && "${AGENTSCREEN_FORCE_INSTALL:-}" != 1 ]]; then
  echo "error: $open_displays Agent Display(s) open; installing would end them. Retry when none is open, or set AGENTSCREEN_FORCE_INSTALL=1. (unknown: swift, from the Command Line Tools, couldn't count them)" >&2
  exit 1
fi
if [[ "$open_displays" != 0 ]]; then
  echo "install.sh: ending $open_displays Agent Display(s)"
fi

installed="/Applications/Agent Screen.app"

# Match the leaf certificate by fingerprint. Renewed certificates can share
# the same Authority name, and codesign accepts the hash from find-identity.
installed_identity() (
  certs="$(mktemp -d)" || return 1
  trap 'rm -rf "$certs"' EXIT
  codesign -dvv --extract-certificates="$certs/cert" "$installed" 2>/dev/null || return 1
  [[ -f "$certs/cert0" ]] || return 1
  leaf="$(shasum -a 1 < "$certs/cert0")" || return 1
  security find-identity -v -p codesigning |
    awk -v hash="${leaf%% *}" '!found && tolower($2) == hash { print $2; found = 1 }'
)

if [[ -z "${AGENTSCREEN_SIGN_IDENTITY:-}" ]]; then
  if [[ -d "$installed" ]] && identity="$(installed_identity)" && [[ -n "$identity" ]]; then
    export AGENTSCREEN_SIGN_IDENTITY="$identity"
  else
    echo "warning: no installed app or matching signing identity. Using default signing." >&2
    echo "macOS will ask for Accessibility and Screen Recording access. Switching signing identities resets Autonomy Mode to Ask." >&2
  fi
fi

if [[ "$local_install" == 1 ]]; then
  echo "install.sh: local install mode (AGENTSCREEN_LOCAL_INSTALL=1): Sparkle auto-update disabled in installed bundle (set AGENTSCREEN_LOCAL_INSTALL=0 to keep Sparkle enabled)"
else
  echo "install.sh: Sparkle auto-update enabled (AGENTSCREEN_LOCAL_INSTALL=0)"
fi

AGENTSCREEN_LOCAL_INSTALL="$local_install" \
AGENTSCREEN_REQUIRE_SIGNING=1 \
scripts/bundle.sh release

built="$ROOT/target/Agent Screen.app"

# Exact PIDs of the GUI app process for a bundle path (never matches
# `AgentScreen mcp`, `AgentScreen share-ios`, etc.).
app_pids() {
  local bin="$1/Contents/MacOS/AgentScreen"
  ps -ax -o pid=,command= | awk -v bin="$bin" '
    {
      pid = $1
      sub(/^[[:space:]]*[0-9]+[[:space:]]+/, "")
      if ($0 == bin || index($0, bin " -psn_") == 1) {
        print pid
      }
    }
  '
}

# A normal quit hands each display's windows back; a kill leaves them to
# macOS, which moves them onto the user's screen.
for app in "$installed" "$built"; do
  pids="$(app_pids "$app")"
  if [[ -n "$pids" ]]; then
    pid_list="${pids//$'\n'/ }"
    echo "install.sh: requesting clean quit for $app (pid: $pid_list)"
    if ! quit_out="$(osascript -e 'on run {appPath}' -e 'tell application appPath to quit' -e 'end run' -- "$app" 2>&1)"; then
      if [[ -n "$(app_pids "$app")" ]]; then
        echo "error: failed to quit $app cleanly via osascript:" >&2
        echo "$quit_out" >&2
        exit 1
      fi
    fi
  fi
done
for _ in $(seq 1 40); do
  if [[ -z "$(app_pids "$installed")" && -z "$(app_pids "$built")" ]]; then
    break
  fi
  sleep 0.25
done
# Never replace the bundle under a copy that is still running.
for app in "$installed" "$built"; do
  still="$(app_pids "$app")"
  if [[ -n "$still" ]]; then
    pid_list="${still//$'\n'/ }"
    echo "error: $app is still running 10 s after it was asked to quit (pid: $pid_list); quit it from the menu bar and retry." >&2
    exit 1
  fi
done

# Record displays.log line count before launch so post-install verification
# inspects only lines written by this launch.
log_file="$HOME/Library/Logs/Agent Screen/displays.log"
log_lines_before=0
if [[ -f "$log_file" ]]; then
  log_lines_before="$(wc -l <"$log_file" | tr -d '[:space:]')"
fi

rm -rf "$installed"
ditto "$built" "$installed"
open "$installed"

# --- Mandatory post-install verification ---
echo "install.sh: running post-install verification on $installed"

# a. Deep strict code signature verification.
codesign --verify --deep --strict "$installed"
echo "verify [ok]: codesign --verify --deep --strict"

# b. Camera entitlement present and true (needed for 60 FPS CoreMediaIO USB iPhone capture).
entitlements_xml="$(codesign -d --entitlements - --xml "$installed")"
cam_entitlement="$(printf '%s' "$entitlements_xml" | plutil -extract 'com\.apple\.security\.device\.camera' raw -)"
if [[ "$cam_entitlement" != true ]]; then
  echo "error: $installed is missing com.apple.security.device.camera=true entitlement (got '$cam_entitlement')" >&2
  printf '%s\n' "$entitlements_xml" >&2
  exit 1
fi
echo "verify [ok]: com.apple.security.device.camera entitlement present"

# c. Bundled adb and scrcpy-server exist and are valid inside the bundle.
adb_path="$installed/Contents/MacOS/adb"
scrcpy_path="$installed/Contents/Resources/scrcpy-server"
if [[ ! -x "$adb_path" || ! -s "$adb_path" ]]; then
  echo "error: bundled adb is missing or not executable at $adb_path" >&2
  exit 1
fi
codesign --verify --strict "$adb_path"
adb_version_out="$("$adb_path" version)"
if ! grep -q "Android Debug Bridge" <<<"$adb_version_out"; then
  echo "error: bundled adb at $adb_path returned unexpected version output:" >&2
  echo "$adb_version_out" >&2
  exit 1
fi
if [[ ! -f "$scrcpy_path" || ! -s "$scrcpy_path" ]]; then
  echo "error: bundled scrcpy-server is missing or empty at $scrcpy_path" >&2
  exit 1
fi
expected_scrcpy_sha="$(awk -F= '/^sha256=/ { print $2; exit }' scripts/scrcpy.sh)"
actual_scrcpy_sha="$(shasum -a 256 "$scrcpy_path" | cut -d' ' -f1)"
if [[ -z "$expected_scrcpy_sha" || "$actual_scrcpy_sha" != "$expected_scrcpy_sha" ]]; then
  echo "error: bundled scrcpy-server sha256 is '$actual_scrcpy_sha', expected '$expected_scrcpy_sha'" >&2
  exit 1
fi
echo "verify [ok]: bundled adb ($(head -n 1 <<<"$adb_version_out")) and scrcpy-server (sha256 ok)"

# d. Sparkle automatic update is disabled for local install.
installed_plist="$installed/Contents/Info.plist"
plutil -lint "$installed_plist"
if [[ "$local_install" == 1 ]]; then
  auto_checks="$(plutil -extract SUEnableAutomaticChecks raw "$installed_plist")"
  auto_update="$(plutil -extract SUAutomaticallyUpdate raw "$installed_plist")"
  allows_auto="$(plutil -extract SUAllowsAutomaticUpdates raw "$installed_plist")"
  if [[ "$auto_checks" != false || "$auto_update" != false || "$allows_auto" != false ]]; then
    echo "error: local install must disable Sparkle automatic updates in Info.plist (SUEnableAutomaticChecks=$auto_checks, SUAutomaticallyUpdate=$auto_update, SUAllowsAutomaticUpdates=$allows_auto)" >&2
    exit 1
  fi
  plist_xml="$(plutil -convert xml1 -o - "$installed_plist")"
  if grep -q "<key>SUFeedURL</key>" <<<"$plist_xml"; then
    echo "error: local install Info.plist must not retain SUFeedURL" >&2
    exit 1
  fi
  if [[ -e "$installed/Contents/Frameworks/Sparkle.framework" ]]; then
    echo "error: local install bundle must not embed Sparkle.framework" >&2
    exit 1
  fi
  echo "verify [ok]: Sparkle automatic checks/updates disabled for local install"
fi

# e. Wait up to 10s for diagnostics to report App: Available, and verify
#    displays.log does not show 'seal forged' for this launch.
print_failure_context() {
  echo "--- diagnostics output ---" >&2
  printf '%s\n' "${diag_out:-<empty>}" >&2
  echo "--- recent displays.log ($log_file) ---" >&2
  if [[ -f "$log_file" ]]; then
    tail -n 40 "$log_file" >&2
  else
    echo "(log file does not exist)" >&2
  fi
}

diag_ok=0
diag_out=""
for _ in $(seq 1 40); do
  if diag_out="$(env -u AGENTSCREEN_INSTANCE "$installed/Contents/MacOS/AgentScreen" diagnostics 2>&1)" \
    && grep -q "^App: Available" <<<"$diag_out"; then
    diag_ok=1
    break
  fi
  sleep 0.25
done
if [[ "$diag_ok" != 1 ]]; then
  echo "error: $installed did not report 'App: Available' within 10 s" >&2
  print_failure_context
  exit 1
fi

read_launch_log() {
  if [[ ! -f "$log_file" ]]; then
    return 0
  fi
  local log_lines_now
  log_lines_now="$(wc -l <"$log_file" | tr -d '[:space:]')"
  if (( log_lines_now < log_lines_before )); then
    cat "$log_file"
  elif (( log_lines_now > log_lines_before )); then
    tail -n +"$((log_lines_before + 1))" "$log_file"
  fi
}

# Give the async displays.log writer a brief window to flush startup lines
# (including any seal-check result emitted during Core::new()).
new_log=""
for _ in $(seq 1 8); do
  new_log="$(read_launch_log)"
  if grep -q "app started" <<<"$new_log"; then
    sleep 0.25
    new_log="$(read_launch_log)"
    break
  fi
  sleep 0.25
done

if grep -q "seal forged" <<<"$new_log"; then
  echo "error: $installed logged 'seal forged' in displays.log on launch (signing identity / keychain seal mismatch)" >&2
  print_failure_context
  exit 1
fi

app_diag_line="$(grep -m 1 "^App: Available" <<<"$diag_out")"
echo "verify [ok]: $app_diag_line (zero 'seal forged' in displays.log)"
echo "$installed"
