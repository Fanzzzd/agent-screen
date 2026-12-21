#!/usr/bin/env bash
# Build Agent Screen.app from the Rust binary.
#
# Usage: scripts/bundle.sh [debug|release]
#
# macOS ties privacy grants and the Autonomy Mode seal to the signature
# and bundle ID. Debug builds and install.sh reuse the installed identity.
# Override with AGENTSCREEN_SIGN_IDENTITY (use "-" for ad-hoc).
#
# Environment flags:
# - AGENTSCREEN_LOCAL_INSTALL=1: for local `install.sh` release builds.
#   Disables Sparkle automatic checks/updates in the generated bundle's
#   Info.plist, omits Sparkle.framework so local builds are never silently
#   overwritten by a published release, and requires a real signing identity
#   unless AGENTSCREEN_ALLOW_ADHOC=1 is set. Leaves resources/Info.plist intact.
# - AGENTSCREEN_REQUIRE_SIGNING=1: refuse ad-hoc ("-") fallback unless
#   AGENTSCREEN_ALLOW_ADHOC=1 is explicitly set.
# - AGENTSCREEN_ALLOW_ADHOC=1: explicitly permit ad-hoc ("-") signing.
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT="$(cd ../.. && pwd)"
config="${1:-debug}"
case "$config" in
  debug|release) ;;
  *)
    echo "error: usage: scripts/bundle.sh [debug|release] (got '$config')" >&2
    exit 1
    ;;
esac

local_install="${AGENTSCREEN_LOCAL_INSTALL:-0}"
case "$local_install" in
  0|1) ;;
  *)
    echo "error: AGENTSCREEN_LOCAL_INSTALL must be 0 or 1, not '$local_install'" >&2
    exit 1
    ;;
esac

require_signing="${AGENTSCREEN_REQUIRE_SIGNING:-0}"
case "$require_signing" in
  0|1) ;;
  *)
    echo "error: AGENTSCREEN_REQUIRE_SIGNING must be 0 or 1, not '$require_signing'" >&2
    exit 1
    ;;
esac
if [[ "$config" == release && "$local_install" == 1 ]]; then
  require_signing=1
fi

allow_adhoc="${AGENTSCREEN_ALLOW_ADHOC:-0}"
case "$allow_adhoc" in
  0|1) ;;
  *)
    echo "error: AGENTSCREEN_ALLOW_ADHOC must be 0 or 1, not '$allow_adhoc'" >&2
    exit 1
    ;;
esac

flags=()
if [[ "$config" == release ]]; then
  flags=(--release)
fi

# Resolve and validate the signing identity up front so missing certificates
# fail immediately instead of after a full cargo build.
identity="${AGENTSCREEN_SIGN_IDENTITY:-}"
installed="/Applications/Agent Screen Dev.app"
if [[ "$config" == debug && -z "$identity" && -d "$installed" ]]; then
  if ! identity="$(bash scripts/installed-identity.sh "$installed")"; then
    echo "warning: no matching signing identity for $installed. Replacing it may lose privacy grants." >&2
    identity=""
  fi
fi
if [[ -z "$identity" ]]; then
  identities="$(security find-identity -v -p codesigning)"
  if [[ "$config" == release ]]; then
    search_order=("Developer ID Application" "Apple Development")
  else
    search_order=("Apple Development" "Developer ID Application")
  fi
  for kind in "${search_order[@]}"; do
    identity="$(awk -F'"' -v kind="$kind" 'index($2, kind) == 1 { print $2; exit }' <<<"$identities")"
    if [[ -n "$identity" ]]; then
      break
    fi
  done
fi
if [[ -z "$identity" || "$identity" == "-" ]]; then
  if [[ "$require_signing" == 1 && "$allow_adhoc" != 1 ]]; then
    echo "error: refusing ad-hoc signing for $config bundle (no valid Developer ID Application or Apple Development identity found, or '-' requested)." >&2
    echo "error: ad-hoc signing wipes macOS privacy grants and triggers 'seal forged' on Autonomy Mode." >&2
    echo "error: set AGENTSCREEN_SIGN_IDENTITY to a real signing identity, or opt in explicitly with AGENTSCREEN_ALLOW_ADHOC=1." >&2
    exit 1
  fi
  identity="-"
  # An ad-hoc signature changes with every build, and macOS drops the
  # grants of a bundle whose signature it no longer recognizes.
  echo "warning: no real signing identity; ad-hoc signing, so privacy grants and keychain seals won't carry over" >&2
fi
sign_label="$identity"
if [[ "$identity" == "-" ]]; then
  sign_label="ad-hoc (-)"
fi

# Build for the macOS that Info.plist says the app needs. rustc writes it
# as the binary's minos and the cc crate passes it to clang. Unset, rustc
# writes 11.0 and the cc crate builds the native shims for the SDK, so
# clang would not warn about an API macOS 15 lacks.
MACOSX_DEPLOYMENT_TARGET="$(/usr/libexec/PlistBuddy -c "Print :LSMinimumSystemVersion" resources/Info.plist)"
if [[ -z "$MACOSX_DEPLOYMENT_TARGET" ]]; then
  echo "error: resources/Info.plist has no LSMinimumSystemVersion" >&2
  exit 1
fi
export MACOSX_DEPLOYMENT_TARGET
cargo build -p agent-screen -p agent-screen-colorsync ${flags[@]+"${flags[@]}"}

target="$ROOT/target"
../../.github/scripts/check-deployment-target.sh "$target/$config/AgentScreen" "$target/$config/agent-screen-colorsync"
# Development builds are a separate app, "Agent Screen Dev", so they never
# take the installed app's privacy grants, socket or agent registration.
if [[ "$config" == release ]]; then
  app="$target/Agent Screen.app"
else
  app="$target/Agent Screen Dev.app"
fi
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$target/$config/AgentScreen" "$app/Contents/MacOS/AgentScreen"
# The ColorSync helper, copied to a root-owned place when the user sets it up (ADR 0009).
cp "$target/$config/agent-screen-colorsync" "$app/Contents/MacOS/agent-screen-colorsync"
cp resources/Info.plist "$app/Contents/Info.plist"
# The crate's version, as the release has it. Sparkle compares
# CFBundleVersion with the feed's, and the template's "1" ranks above every
# 0.x release, so an installed local build said it was up to date while
# showing version 0.1.0.
# A Nightly build's AGENTSCREEN_VERSION (release.sh) goes in instead, and
# CFBundleVersion has it with ".nightly.": Sparkle ignores everything from
# a '-' on.
version="${AGENTSCREEN_VERSION:-$(awk -F'"' '/^version/ { print $2; exit }' Cargo.toml)}"
if [[ -z "$version" ]]; then
  echo "error: could not determine package version from Cargo.toml or AGENTSCREEN_VERSION" >&2
  exit 1
fi
plutil -replace CFBundleShortVersionString -string "$version" "$app/Contents/Info.plist"
plutil -replace CFBundleVersion -string "${version/-nightly./.nightly.}" "$app/Contents/Info.plist"
if [[ "$config" != release ]]; then
  plutil -replace CFBundleIdentifier -string app.agentscreen.AgentScreen.dev "$app/Contents/Info.plist"
  plutil -replace CFBundleName -string "Agent Screen Dev" "$app/Contents/Info.plist"
  plutil -replace CFBundleDisplayName -string "Agent Screen Dev" "$app/Contents/Info.plist"
elif [[ "$local_install" == 1 ]]; then
  # Local install.sh builds must never be silently overwritten by a published
  # release on the Sparkle appcast. Disable automatic Sparkle checks/updates
  # in the generated bundle's Info.plist (keeping resources/Info.plist and
  # release.sh bundles intact) and omit Sparkle.framework below so
  # mac::update::start() cleanly skips Sparkle with zero warnings or popups.
  plutil -replace SUEnableAutomaticChecks -bool false "$app/Contents/Info.plist"
  plutil -replace SUAutomaticallyUpdate -bool false "$app/Contents/Info.plist"
  plutil -replace SUAllowsAutomaticUpdates -bool false "$app/Contents/Info.plist"
  plutil -remove SUFeedURL "$app/Contents/Info.plist"
fi
plutil -lint "$app/Contents/Info.plist"
# AppIcon.icon is the Icon Composer source. macOS 26 draws the icon from
# Assets.car (Liquid Glass, Dark, Tinted, Clear); older macOS uses AppIcon.icns.
# After editing the .icon, rebuild Assets.car with:
#   xcrun actool resources/AppIcon.icon --compile <dir> --platform macosx \
#     --minimum-deployment-target 15.0 --app-icon AppIcon --output-partial-info-plist <dir>/p.plist
# and the Settings window's flat copy, assets/app-icon.png, from AppIcon.icns:
#   iconutil -c iconset resources/AppIcon.icns -o <dir>/i.iconset
#   cp <dir>/i.iconset/icon_128x128@2x.png assets/app-icon.png
cp resources/AppIcon.icns "$app/Contents/Resources/AppIcon.icns"
cp resources/Assets.car "$app/Contents/Resources/Assets.car"
# The on-device scrcpy server streams Android phones as H.264 and takes
# their input. It is a Java archive the app pushes to the phone, not code
# this Mac runs, so the bundle's signature seals it as a resource.
# Apache 2.0 §4(a) requires shipping the full license alongside the binary.
scrcpy_server="$(scripts/scrcpy.sh)"
cp "$scrcpy_server" "$app/Contents/Resources/scrcpy-server"
cp resources/scrcpy-LICENSE.txt "$app/Contents/Resources/scrcpy-LICENSE.txt"
cp resources/webpki-roots-LICENSE.txt "$app/Contents/Resources/"
# Official Android Debug Bridge (`adb`) for zero-setup Android USB/wireless
# control. Placed in Contents/MacOS/ so codesign and Apple notarization treat
# it as a nested executable under the hardened runtime, alongside NOTICE.txt.
adb_bin="$(scripts/adb.sh)"
cp "$adb_bin" "$app/Contents/MacOS/adb"
chmod 755 "$app/Contents/MacOS/adb"
cp "$(dirname "$adb_bin")/NOTICE.txt" "$app/Contents/Resources/adb-NOTICE.txt"
cp ../../THIRD_PARTY_NOTICES.md "$app/Contents/Resources/THIRD_PARTY_NOTICES.md"
# Release builds update themselves through Sparkle (ADR 0012). Agent Screen
# isn't sandboxed, so Sparkle's XPC services, which only sandboxed apps
# need, stay out. Local install builds (AGENTSCREEN_LOCAL_INSTALL=1) omit
# Sparkle.framework so update::start() never runs background checks.
if [[ "$config" == release && "$local_install" != 1 ]]; then
  sparkle="$(scripts/sparkle.sh)"
  mkdir -p "$app/Contents/Frameworks"
  ditto "$sparkle/Sparkle.framework" "$app/Contents/Frameworks/Sparkle.framework"
  rm -rf "$app/Contents/Frameworks/Sparkle.framework/Versions/B/XPCServices"
elif [[ "$config" == release ]]; then
  echo "bundle.sh: local install (AGENTSCREEN_LOCAL_INSTALL=1): disabled Sparkle auto-update in generated Info.plist and omitted Sparkle.framework"
fi

echo "bundle.sh: signing $app with identity: $sign_label"

# Release builds run under the hardened runtime, as the notarized DMG does,
# so the installed app behaves like the one users download.
options=()
nested=()
if [[ "$identity" != "-" ]]; then
  if [[ "$config" == release ]]; then
    options=(--options runtime)
  fi
  nested=("${options[@]+"${options[@]}"}" --timestamp)
fi
codesign --force ${nested[@]+"${nested[@]}"} --sign "$identity" "$app/Contents/MacOS/agent-screen-colorsync"
codesign --force ${nested[@]+"${nested[@]}"} --sign "$identity" "$app/Contents/MacOS/adb"
# Sparkle's parts inside out, then the framework; notarization wants each
# under the hardened runtime with a secure timestamp.
framework="$app/Contents/Frameworks/Sparkle.framework"
if [[ -d "$framework" ]]; then
  for part in "$framework/Versions/B/Autoupdate" "$framework/Versions/B/Updater.app" "$framework"; do
    codesign --force ${nested[@]+"${nested[@]}"} --sign "$identity" "$part"
  done
fi
codesign --force ${options[@]+"${options[@]}"} --sign "$identity" "$app"
codesign --verify --deep --strict "$app"
echo "$app (signed: $sign_label)"
