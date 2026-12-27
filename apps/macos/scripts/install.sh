#!/usr/bin/env bash
# Build, install, open and verify Agent Screen (release) or Agent Screen Dev (debug).
#
# Usage: scripts/install.sh [release|debug]
#
# The installed copy keeps Screen Recording and Accessibility grants (and
# for team-signed release builds, the Autonomy Mode keychain seal), which
# follow the bundle id and signature. The installer builds into a temporary
# staging bundle and verifies it against the installed copy's designated
# requirement before quitting the app or replacing the bundle.
#
# Environment flags:
# - AGENTSCREEN_LOCAL_INSTALL=1 (default): for release installs, disables
#   Sparkle automatic checks and updates in the installed bundle's Info.plist
#   and omits Sparkle.framework so a local build is never silently overwritten
#   by a published release. Set AGENTSCREEN_LOCAL_INSTALL=0 to keep Sparkle
#   enabled.
# - AGENTSCREEN_SIGN_IDENTITY: explicit code-signing identity. Refuses ad-hoc
#   signing unless AGENTSCREEN_ALLOW_ADHOC=1 is explicitly set. Never skips
#   the designated-requirement compatibility check.
# - AGENTSCREEN_ALLOW_ADHOC=1: explicitly permit ad-hoc ("-") signing.
# - AGENTSCREEN_FORCE_INSTALL=1: proceed even while Agent Displays are open.
# - AGENTSCREEN_INSTALL_DIR: override `/Applications` (useful for testing).
set -euo pipefail

cd "$(dirname "$0")/.."
# shellcheck source=apps/macos/scripts/signing.sh
source scripts/signing.sh
ROOT="$(cd ../.. && pwd -P)"
config="${1:-release}"
installed="$(installed_app "$config")"
built="$ROOT/target/${installed##*/}"

local_install="${AGENTSCREEN_LOCAL_INSTALL:-1}"
case "$local_install" in
  0|1) ;;
  *)
    echo "error: AGENTSCREEN_LOCAL_INSTALL must be 0 or 1, not '$local_install'" >&2
    exit 1
    ;;
esac

if [[ "$config" == release ]]; then
  if [[ "$local_install" == 1 ]]; then
    echo "install.sh: local install mode (AGENTSCREEN_LOCAL_INSTALL=1): Sparkle auto-update disabled in installed bundle (set AGENTSCREEN_LOCAL_INSTALL=0 to keep Sparkle enabled)"
  else
    echo "install.sh: Sparkle auto-update enabled (AGENTSCREEN_LOCAL_INSTALL=0)"
  fi
fi

stage="$(mktemp -d "${installed%/*}/.agent-screen.XXXXXXXX")"
trap 'rm -rf "$stage"' EXIT
candidate="$stage/${installed##*/}"

AGENTSCREEN_LOCAL_INSTALL="$local_install" \
AGENTSCREEN_REQUIRE_SIGNING=1 \
AGENTSCREEN_BUNDLE_OUT="$candidate" \
scripts/bundle.sh "$config"

if [[ ! -d "$candidate" ]]; then
  echo "error: bundle.sh did not produce $candidate" >&2
  exit 1
fi
codesign --verify --deep --strict "$candidate"
mode=install
if [[ -e "$installed" || -L "$installed" ]]; then
  codesign --verify --strict "$installed"
  requirement="$(codesign -d -r- "$installed" 2>/dev/null | sed -n 's/^designated => //p')"
  if [[ -z "$requirement" ]] || ! codesign --verify --strict -R="$requirement" "$candidate"; then
    echo "error: the new signature does not meet the designated requirement of $installed. Leaving it in place to preserve privacy grants (and Autonomy Mode on team-signed release builds)." >&2
    exit 1
  fi
  mode=replace
fi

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

# A normal quit hands each display's windows back; a kill leaves them to
# macOS, which moves them onto the user's screen. Never replace the bundle
# under a copy that is still running, and swap atomically so a failed copy
# never removes the installed app.
# shellcheck disable=SC2016
swift -e '
import AppKit
let args = CommandLine.arguments
let (installed, built, candidate) = (args[1], args[2], args[3])
func canonical(_ url: URL) -> String {
    url.standardizedFileURL.resolvingSymlinksInPath().path
}
let targets = Set([installed, built].map { canonical(URL(fileURLWithPath: $0)) })
func running() -> [NSRunningApplication] {
    NSWorkspace.shared.runningApplications.filter {
        $0.bundleURL.map { targets.contains(canonical($0)) } ?? false
    }
}
for app in running() { app.terminate() }
let deadline = Date().addingTimeInterval(10)
while !running().isEmpty {
    guard Date() < deadline else {
        let still = running().compactMap { $0.bundleURL?.path }.joined(separator: ", ")
        fputs("error: \(still) is still running 10 s after it was asked to quit; quit it from the menu bar and retry.\n", stderr)
        exit(1)
    }
    RunLoop.current.run(until: Date().addingTimeInterval(0.1))
}
let flags = args[4] == "replace" ? RENAME_SWAP : RENAME_EXCL
if renamex_np(candidate, installed, UInt32(flags)) != 0 {
    perror("install")
    exit(1)
}' "$installed" "$built" "$candidate" "$mode"
rm -rf "$stage"

# Record the displays log line count before launch so post-install verification
# inspects only lines written by this launch.
if [[ "$config" == debug ]]; then
  log_file="$HOME/Library/Logs/Agent Screen/displays-dev.log"
else
  log_file="$HOME/Library/Logs/Agent Screen/displays.log"
fi
log_lines_before=0
if [[ -f "$log_file" ]]; then
  log_lines_before="$(wc -l <"$log_file" | tr -d '[:space:]')"
fi

open "$installed"

# --- Mandatory post-install verification ---
echo "install.sh: running post-install verification on $installed"

# a. Deep strict code signature verification.
codesign --verify --deep --strict "$installed"
echo "verify [ok]: codesign --verify --deep --strict"

# b. Bundled adb and scrcpy-server exist and are valid inside the bundle.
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

# c. Info.plist is valid, and Sparkle automatic update is disabled for local
#    release installs (debug builds never embed Sparkle.framework).
installed_plist="$installed/Contents/Info.plist"
plutil -lint "$installed_plist"
if [[ "$config" == release && "$local_install" == 1 ]]; then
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
elif [[ "$config" == debug ]]; then
  if [[ -e "$installed/Contents/Frameworks/Sparkle.framework" ]]; then
    echo "error: debug bundle must not embed Sparkle.framework" >&2
    exit 1
  fi
fi

# d. Wait up to 10s for diagnostics to report App: Available, and verify
#    the displays log does not show 'seal forged' for this launch.
print_failure_context() {
  echo "--- diagnostics output ---" >&2
  printf '%s\n' "${diag_out:-<empty>}" >&2
  echo "--- recent displays log ($log_file) ---" >&2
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

# Give the async displays log writer a brief window to flush startup lines
# (including the new 'app started' line and any seal-check result emitted
# during Core::new()).
new_log=""
started_line=""
for _ in $(seq 1 12); do
  new_log="$(read_launch_log)"
  started_line="$(grep -E "app started pid=[0-9]+" <<<"$new_log" | tail -n 1 || true)"
  if [[ -n "$started_line" ]]; then
    sleep 0.25
    new_log="$(read_launch_log)"
    started_line="$(grep -E "app started pid=[0-9]+" <<<"$new_log" | tail -n 1 || true)"
    break
  fi
  sleep 0.25
done

if [[ -z "$started_line" ]]; then
  echo "error: $installed did not emit a new 'app started' entry in $log_file within 3 s (another instance may have answered diagnostics)" >&2
  print_failure_context
  exit 1
fi

started_pid="$(sed -n 's/.*app started pid=\([0-9][0-9]*\).*/\1/p' <<<"$started_line")"
started_exec="$(ps -p "$started_pid" -o comm= 2>/dev/null | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//' || true)"
if [[ -z "$started_exec" ]]; then
  echo "error: launched process pid=$started_pid from $log_file is not running" >&2
  print_failure_context
  exit 1
fi
if [[ -e "$started_exec" ]]; then
  started_exec="$(cd "$(dirname "$started_exec")" && pwd -P)/$(basename "$started_exec")"
fi
expected_exec="$installed/Contents/MacOS/AgentScreen"
if [[ "$started_exec" != "$expected_exec" ]]; then
  echo "error: launched process pid=$started_pid runs '$started_exec', expected '$expected_exec'" >&2
  print_failure_context
  exit 1
fi

if grep -q "seal forged" <<<"$new_log"; then
  echo "error: $installed logged 'seal forged' in $log_file on launch (Autonomy Mode seal verification failed)" >&2
  print_failure_context
  exit 1
fi

app_diag_line="$(grep -m 1 "^App: Available" <<<"$diag_out")"
echo "verify [ok]: $app_diag_line (pid $started_pid, zero 'seal forged' in $(basename "$log_file"))"
echo "$installed"
