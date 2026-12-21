#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=apps/macos/scripts/signing.sh
source "$root/apps/macos/scripts/signing.sh"
work="$(mktemp -d)"
work="$(cd "$work" && pwd -P)"
cleanup() {
  if [[ -f "$work/pids" ]]; then
    while IFS= read -r pid; do
      [[ -n "$pid" ]] && kill "$pid" 2>/dev/null || true
    done <"$work/pids"
  fi
  rm -rf "$work"
}
trap cleanup EXIT

export HOME="$work/home"
export AGENTSCREEN_INSTALL_DIR="$work/Applications"
mkdir -p "$HOME/Library/Logs/Agent Screen" "$AGENTSCREEN_INSTALL_DIR"
unset AGENTSCREEN_SIGN_IDENTITY AGENTSCREEN_LOCAL_INSTALL AGENTSCREEN_REQUIRE_SIGNING AGENTSCREEN_ALLOW_ADHOC AGENTSCREEN_BUNDLE_OUT

assert_no_stage_dirs() {
  local leftover
  leftover="$(find "$AGENTSCREEN_INSTALL_DIR" -maxdepth 1 -name '.agent-screen.*')"
  [[ -z "$leftover" ]]
}

dev="$(installed_app debug)"
release="$(installed_app release)"
[[ "$dev" == "$work/Applications/Agent Screen Dev.app" ]]
[[ "$release" == "$work/Applications/Agent Screen.app" ]]

# A system binary supplies a real leaf certificate without a CI signing key.
codesign -d --extract-certificates="$work/cert" /usr/bin/true
leaf="$(shasum -a 1 < "$work/cert0" | awk '{ print toupper($1) }')"
security() {
  echo '1) OTHER "Apple Development: First"'
  echo "2) $leaf \"Developer ID Application: Second\""
}
cp /usr/bin/true "$dev"
[[ "$(signing_identity "$dev")" == "$leaf" ]]
[[ "$(signing_identity "$release")" == "Developer ID Application: Second" ]]

security() { echo '1) OTHER "Apple Development: First"'; }
if signing_identity "$dev" 2>"$work/log"; then exit 1; fi
grep -Fq "no matching signing identity for $dev" "$work/log"
[[ "$(signing_identity "$release")" == "Apple Development: First" ]]

mv "$dev" "$release"
[[ "$(signing_identity "$dev")" == "Apple Development: First" ]]
security() {
  echo '1) OTHER "Apple Development: First"'
  echo "2) $leaf \"Developer ID Application: Second\""
}
[[ "$(signing_identity "$dev")" == "Apple Development: First" ]]
security() { echo "1) $leaf \"Developer ID Application: Second\""; }
[[ "$(signing_identity "$dev")" == "Developer ID Application: Second" ]]
[[ "$(AGENTSCREEN_SIGN_IDENTITY=explicit signing_identity "$release")" == explicit ]]
security() { :; }
[[ "$(signing_identity "$dev")" == - ]]

# Exercise the installer with tiny signed Mach-O bundles. Never launch the real app.
scripts="$work/apps/macos/scripts"
fixture="$work/fixture/Agent Screen Dev.app"
mkdir -p \
  "$scripts" \
  "$fixture/Contents/MacOS" \
  "$fixture/Contents/Resources" \
  "$work/target/Agent Screen Dev.app" \
  "$work/target/Agent Screen.app" \
  "$work/bin"
printf 'keep-dev-target\n' >"$work/target/Agent Screen Dev.app/sentinel"
printf 'keep-release-target\n' >"$work/target/Agent Screen.app/sentinel"
cp "$root"/apps/macos/scripts/{install,signing}.sh "$scripts/"

cat >"$scripts/bundle.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
work="$(cd "$(dirname "$0")/../../.." && pwd -P)"
{
  printf 'arg=%s\n' "${1:-}"
  printf 'local_install=%s\n' "${AGENTSCREEN_LOCAL_INSTALL:-}"
  printf 'require_signing=%s\n' "${AGENTSCREEN_REQUIRE_SIGNING:-}"
  printf 'sign_identity=%s\n' "${AGENTSCREEN_SIGN_IDENTITY:-}"
  printf 'bundle_out=%s\n' "${AGENTSCREEN_BUNDLE_OUT:-}"
} >"$work/bundle-call"
[[ -n "${AGENTSCREEN_BUNDLE_OUT:-}" ]]
if [[ "${1:-}" == release ]]; then
  src="$work/fixture/Agent Screen.app"
else
  src="$work/fixture/Agent Screen Dev.app"
fi
ditto "$src" "$AGENTSCREEN_BUNDLE_OUT"
EOF
chmod +x "$scripts/bundle.sh"

cat >"$work/bin/open" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
work="$(cd "$(dirname "$0")/.." && pwd -P)"
printf '%s\n' "${1:-}" >>"$work/open-calls"
log_dir="$HOME/Library/Logs/Agent Screen"
mkdir -p "$log_dir"
if [[ "${1:-}" == *"Agent Screen Dev.app" ]]; then
  log="$log_dir/displays-dev.log"
else
  log="$log_dir/displays.log"
fi
if [[ -n "${TEST_SKIP_APP_STARTED:-}" ]]; then
  exit 0
fi
if [[ -n "${TEST_WRONG_EXEC_PID:-}" ]]; then
  /bin/sleep 120 </dev/null >/dev/null 2>&1 &
  pid=$!
else
  "$1/Contents/MacOS/AgentScreen" </dev/null >/dev/null 2>&1 &
  pid=$!
fi
printf '%s\n' "$pid" >>"$work/pids"
printf '%s\n' "$pid" >"$work/last-pid"
printf '2026-12-21T00:00:00Z app started pid=%s version=0.0.0 channel=dev\n' "$pid" >>"$log"
if [[ -n "${TEST_EMIT_SEAL_FORGED:-}" ]]; then
  echo "2026-12-21T00:00:00Z seal forged" >>"$log"
fi
EOF
chmod +x "$work/bin/open"
: >"$work/open-calls"

cat >"$work/agent.c" <<'EOF'
#include <stdio.h>
#include <string.h>
#include <unistd.h>
int main(int argc, char **argv) {
  if (argc > 1 && strcmp(argv[1], "diagnostics") == 0) {
    puts("App: Available; test");
    return 0;
  }
  sleep(120);
  return 0;
}
EOF
cat >"$work/adb.c" <<'EOF'
#include <stdio.h>
int main(void) { puts("Android Debug Bridge version 0.0.0-test"); return 0; }
EOF
cc -o "$fixture/Contents/MacOS/AgentScreen" "$work/agent.c"
cc -o "$fixture/Contents/MacOS/adb" "$work/adb.c"

printf 'fixture-scrcpy-server\n' >"$fixture/Contents/Resources/scrcpy-server"
scrcpy_sha="$(shasum -a 256 "$fixture/Contents/Resources/scrcpy-server" | cut -d' ' -f1)"
printf 'sha256=%s\n' "$scrcpy_sha" >"$scripts/scrcpy.sh"

export PATH="$work/bin:$PATH" AGENTSCREEN_FORCE_INSTALL=1 AGENTSCREEN_SIGN_IDENTITY=-
plist="$fixture/Contents/Info.plist"
cp "$root/apps/macos/resources/Info.plist" "$plist"
plutil -replace CFBundleIdentifier -string app.agentscreen.AgentScreen.dev "$plist"

assert_bundle_call() {
  local expected_arg="$1" expected_local="$2" expected_name="$3"
  grep -Fxq "arg=$expected_arg" "$work/bundle-call"
  grep -Fxq "local_install=$expected_local" "$work/bundle-call"
  grep -Fxq "require_signing=1" "$work/bundle-call"
  grep -Fxq "sign_identity=-" "$work/bundle-call"
  local out
  out="$(sed -n 's/^bundle_out=//p' "$work/bundle-call")"
  [[ "$out" == "$AGENTSCREEN_INSTALL_DIR/.agent-screen."*"/$expected_name" ]]
  [[ "$out" != "$work/target/"* ]]
}

for version in 1 2; do
  plutil -replace CFBundleVersion -string "$version" "$plist"
  codesign -f -s - "$fixture/Contents/MacOS/adb"
  codesign -f -s - -r='designated => identifier "app.agentscreen.AgentScreen.dev"' "$fixture"
  "$scripts/install.sh" debug
  assert_bundle_call debug 1 "Agent Screen Dev.app"
  cmp "$plist" "$dev/Contents/Info.plist"
  assert_no_stage_dirs
done
[[ "$(cat "$work/target/Agent Screen Dev.app/sentinel")" == "keep-dev-target" ]]

# Incompatible Dev signature must fail before quitting, replacing or touching target/.
dev_pid="$(cat "$work/last-pid")"
open_count_before="$(wc -l <"$work/open-calls" | tr -d '[:space:]')"
codesign -f -s - "$fixture/Contents/MacOS/adb"
codesign -f -s - -i incompatible "$fixture"
codesign --verify --deep --strict "$fixture"
if "$scripts/install.sh" debug >"$work/log" 2>&1; then exit 1; fi
grep -q 'designated requirement' "$work/log"
codesign --verify --deep --strict -R='identifier "app.agentscreen.AgentScreen.dev"' "$dev"
kill -0 "$dev_pid"
[[ "$(wc -l <"$work/open-calls" | tr -d '[:space:]')" == "$open_count_before" ]]
cmp /usr/bin/true "$release"
[[ "$(cat "$work/target/Agent Screen Dev.app/sentinel")" == "keep-dev-target" ]]
assert_no_stage_dirs

# Post-install verification must fail when diagnostics succeeds without a new
# 'app started' log record, when the started PID belongs to another executable,
# or when the launch logs 'seal forged'.
codesign -f -s - "$fixture/Contents/MacOS/adb"
codesign -f -s - -r='designated => identifier "app.agentscreen.AgentScreen.dev"' "$fixture"
if TEST_SKIP_APP_STARTED=1 "$scripts/install.sh" debug >"$work/log" 2>&1; then exit 1; fi
grep -q "did not emit a new 'app started' entry" "$work/log"

if TEST_WRONG_EXEC_PID=1 "$scripts/install.sh" debug >"$work/log" 2>&1; then exit 1; fi
grep -Fq "expected '$dev/Contents/MacOS/AgentScreen'" "$work/log"

if TEST_EMIT_SEAL_FORGED=1 "$scripts/install.sh" debug >"$work/log" 2>&1; then exit 1; fi
grep -q 'seal forged' "$work/log"

# Release local install with a normal default ad-hoc signature (cdhash designated
# requirement, no custom -r), followed by a rebuilt ad-hoc upgrade that must be
# refused without quitting or replacing the original bundle.
mv "$release" "$work/reference"
plutil -replace CFBundleIdentifier -string app.agentscreen.AgentScreen "$plist"
plutil -replace CFBundleVersion -string 1 "$plist"
plutil -replace SUEnableAutomaticChecks -bool false "$plist"
plutil -replace SUAutomaticallyUpdate -bool false "$plist"
plutil -replace SUAllowsAutomaticUpdates -bool false "$plist"
plutil -remove SUFeedURL "$plist"
codesign -f -s - "$fixture/Contents/MacOS/adb"
codesign -f -s - "$fixture"
release_fixture="$work/fixture/Agent Screen.app"
mv "$fixture" "$release_fixture"
"$scripts/install.sh"
assert_bundle_call release 1 "Agent Screen.app"
codesign --verify --deep --strict "$release"
codesign -d -r- "$release" 2>/dev/null | grep -q 'cdhash'
codesign --verify --deep --strict -R='identifier "app.agentscreen.AgentScreen.dev"' "$dev"
[[ "$(cat "$work/target/Agent Screen.app/sentinel")" == "keep-release-target" ]]
assert_no_stage_dirs

release_pid="$(cat "$work/last-pid")"
cp "$release/Contents/Info.plist" "$work/release-v1.plist"
open_count_before="$(wc -l <"$work/open-calls" | tr -d '[:space:]')"
plutil -replace CFBundleVersion -string 2 "$release_fixture/Contents/Info.plist"
codesign -f -s - "$release_fixture/Contents/MacOS/adb"
codesign -f -s - "$release_fixture"
if "$scripts/install.sh" >"$work/log" 2>&1; then exit 1; fi
assert_bundle_call release 1 "Agent Screen.app"
grep -q 'designated requirement' "$work/log"
if AGENTSCREEN_LOCAL_INSTALL=0 "$scripts/install.sh" >"$work/log" 2>&1; then exit 1; fi
assert_bundle_call release 0 "Agent Screen.app"
grep -q 'designated requirement' "$work/log"
cmp "$work/release-v1.plist" "$release/Contents/Info.plist"
kill -0 "$release_pid"
[[ "$(wc -l <"$work/open-calls" | tr -d '[:space:]')" == "$open_count_before" ]]
[[ "$(cat "$work/target/Agent Screen.app/sentinel")" == "keep-release-target" ]]
assert_no_stage_dirs

# Real bundle.sh up-front guards: refuse missing Dev signing identity, refuse
# ad-hoc when required, and validate AGENTSCREEN_BUNDLE_OUT before invoking cargo.
unset AGENTSCREEN_SIGN_IDENTITY
ln -s /usr/bin/false "$work/bin/cargo"
cat >"$work/bin/security" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
chmod +x "$work/bin/security"

if "$root/apps/macos/scripts/bundle.sh" >"$work/log" 2>&1; then exit 1; fi
grep -Fq "no matching signing identity for $dev" "$work/log"

mkdir -p "$work/EmptyApps"
if AGENTSCREEN_INSTALL_DIR="$work/EmptyApps" AGENTSCREEN_REQUIRE_SIGNING=1 \
  "$root/apps/macos/scripts/bundle.sh" release >"$work/log" 2>&1; then
  exit 1
fi
grep -Fq "refusing ad-hoc signing" "$work/log"

if AGENTSCREEN_INSTALL_DIR="$work/EmptyApps" \
  AGENTSCREEN_BUNDLE_OUT="$work/EmptyApps/Agent Screen Dev.app" \
  "$root/apps/macos/scripts/bundle.sh" debug >"$work/log" 2>&1; then
  exit 1
fi
grep -Fq "must be separate from the install directory" "$work/log"

if AGENTSCREEN_INSTALL_DIR="$work/EmptyApps" \
  AGENTSCREEN_BUNDLE_OUT="$work/not-a-bundle" \
  "$root/apps/macos/scripts/bundle.sh" debug >"$work/log" 2>&1; then
  exit 1
fi
grep -Fq "must end in .app" "$work/log"

mkdir -p "$release/Contents/Resources/Helper.app"
echo "keep-helper" >"$release/Contents/Resources/Helper.app/sentinel"
if AGENTSCREEN_BUNDLE_OUT="$release/Contents/Resources/Helper.app" \
  "$root/apps/macos/scripts/bundle.sh" release >"$work/log" 2>&1; then
  exit 1
fi
grep -Fq "must not be inside an existing .app bundle" "$work/log"
[[ "$(cat "$release/Contents/Resources/Helper.app/sentinel")" == "keep-helper" ]]

ln -s "$release/Contents/Resources" "$work/nested-resources-link"
if AGENTSCREEN_BUNDLE_OUT="$work/nested-resources-link/Helper.app" \
  "$root/apps/macos/scripts/bundle.sh" release >"$work/log" 2>&1; then
  exit 1
fi
grep -Fq "must not be inside an existing .app bundle" "$work/log"
[[ "$(cat "$release/Contents/Resources/Helper.app/sentinel")" == "keep-helper" ]]

mkdir -p "$release/Helper.app"
echo "keep-app-helper" >"$release/Helper.app/sentinel"
ln -s "$release" "$work/installed-app-link"
if AGENTSCREEN_BUNDLE_OUT="$work/installed-app-link/Helper.app" \
  "$root/apps/macos/scripts/bundle.sh" release >"$work/log" 2>&1; then
  exit 1
fi
grep -Fq "must not be inside an existing .app bundle" "$work/log"
[[ "$(cat "$release/Helper.app/sentinel")" == "keep-app-helper" ]]

mkdir -p "$AGENTSCREEN_INSTALL_DIR/Subfolder/Helper.app"
echo "keep-subfolder-helper" >"$AGENTSCREEN_INSTALL_DIR/Subfolder/Helper.app/sentinel"
if AGENTSCREEN_BUNDLE_OUT="$AGENTSCREEN_INSTALL_DIR/Subfolder/Helper.app" \
  "$root/apps/macos/scripts/bundle.sh" release >"$work/log" 2>&1; then
  exit 1
fi
grep -Fq "must be separate from the install directory" "$work/log"
[[ "$(cat "$AGENTSCREEN_INSTALL_DIR/Subfolder/Helper.app/sentinel")" == "keep-subfolder-helper" ]]

echo "test-signing: all passed"
