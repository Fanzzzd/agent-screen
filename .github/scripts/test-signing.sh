#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=apps/macos/scripts/signing.sh
source "$root/apps/macos/scripts/signing.sh"
work="$(mktemp -d)"
work="$(cd "$work" && pwd -P)"
trap 'rm -rf "$work"' EXIT
export HOME="$work/home"
export AGENTSCREEN_INSTALL_DIR="$work/Applications"
mkdir -p "$HOME/Library/Logs/Agent Screen" "$AGENTSCREEN_INSTALL_DIR"
unset AGENTSCREEN_SIGN_IDENTITY AGENTSCREEN_LOCAL_INSTALL AGENTSCREEN_REQUIRE_SIGNING AGENTSCREEN_ALLOW_ADHOC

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

# Exercise the installer with a tiny signed Mach-O bundle. Never launch the real app.
scripts="$work/apps/macos/scripts"
built="$work/target/Agent Screen Dev.app"
mkdir -p "$scripts" "$built/Contents/MacOS" "$built/Contents/Resources" "$work/bin"
cp "$root"/apps/macos/scripts/{install,signing}.sh "$scripts/"
ln -s /usr/bin/true "$scripts/bundle.sh"

cat >"$work/bin/open" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
log_dir="$HOME/Library/Logs/Agent Screen"
mkdir -p "$log_dir"
if [[ "${1:-}" == *"Agent Screen Dev.app" ]]; then
  log="$log_dir/displays-dev.log"
else
  log="$log_dir/displays.log"
fi
echo "app started" >>"$log"
if [[ -n "${TEST_EMIT_SEAL_FORGED:-}" ]]; then
  echo "seal forged" >>"$log"
fi
EOF
chmod +x "$work/bin/open"

cat >"$work/agent.c" <<'EOF'
#include <stdio.h>
int main(void) { puts("App: Available; test"); return 0; }
EOF
cat >"$work/adb.c" <<'EOF'
#include <stdio.h>
int main(void) { puts("Android Debug Bridge version 0.0.0-test"); return 0; }
EOF
cc -o "$built/Contents/MacOS/AgentScreen" "$work/agent.c"
cc -o "$built/Contents/MacOS/adb" "$work/adb.c"

printf 'fixture-scrcpy-server\n' >"$built/Contents/Resources/scrcpy-server"
scrcpy_sha="$(shasum -a 256 "$built/Contents/Resources/scrcpy-server" | cut -d' ' -f1)"
printf 'sha256=%s\n' "$scrcpy_sha" >"$scripts/scrcpy.sh"

export PATH="$work/bin:$PATH" AGENTSCREEN_FORCE_INSTALL=1 AGENTSCREEN_SIGN_IDENTITY=-
plist="$built/Contents/Info.plist"
cp "$root/apps/macos/resources/Info.plist" "$plist"
plutil -replace CFBundleIdentifier -string app.agentscreen.AgentScreen.dev "$plist"

for version in 1 2; do
  plutil -replace CFBundleVersion -string "$version" "$plist"
  codesign -f -s - "$built/Contents/MacOS/adb"
  codesign -f -s - -r='designated => identifier "app.agentscreen.AgentScreen.dev"' "$built"
  "$scripts/install.sh" debug
  cmp "$plist" "$dev/Contents/Info.plist"
done

codesign -f -s - "$built/Contents/MacOS/adb"
codesign -f -s - -i incompatible "$built"
codesign --verify --deep --strict "$built"
if "$scripts/install.sh" debug >"$work/log" 2>&1; then exit 1; fi
grep -q 'designated requirement' "$work/log"
codesign --verify --deep --strict -R='identifier "app.agentscreen.AgentScreen.dev"' "$dev"
cmp /usr/bin/true "$release"

# Post-install verification must fail when the Dev log reports 'seal forged'.
codesign -f -s - "$built/Contents/MacOS/adb"
codesign -f -s - -r='designated => identifier "app.agentscreen.AgentScreen.dev"' "$built"
if TEST_EMIT_SEAL_FORGED=1 "$scripts/install.sh" debug >"$work/log" 2>&1; then exit 1; fi
grep -q 'seal forged' "$work/log"

mv "$release" "$work/reference"
plutil -replace CFBundleIdentifier -string app.agentscreen.AgentScreen "$plist"
plutil -replace SUEnableAutomaticChecks -bool false "$plist"
plutil -replace SUAutomaticallyUpdate -bool false "$plist"
plutil -replace SUAllowsAutomaticUpdates -bool false "$plist"
plutil -remove SUFeedURL "$plist"
codesign -f -s - "$built/Contents/MacOS/adb"
codesign -f -s - "$built"
mv "$built" "$work/target/Agent Screen.app"
"$scripts/install.sh"
codesign --verify --deep --strict -R='identifier "app.agentscreen.AgentScreen"' "$release"
codesign --verify --deep --strict -R='identifier "app.agentscreen.AgentScreen.dev"' "$dev"

# A normal debug build must not fall back when the Dev key is unavailable,
# and release/required signing must refuse ad-hoc before invoking cargo.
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

echo "test-signing: all passed"
