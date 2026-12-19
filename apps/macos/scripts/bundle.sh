#!/usr/bin/env bash
# Build Agent Screen.app from the Rust binary.
#
# Usage: scripts/bundle.sh [debug|release]
#
# Signing: macOS ties Screen Recording and Accessibility grants to the code
# signature and bundle id. Debug builds and install.sh reuse the installed app's signing
# identity when available. Otherwise we try Apple Development first,
# then Developer ID Application, then ad-hoc signing.
# Override with AGENTSCREEN_SIGN_IDENTITY (use "-" for ad-hoc).
set -euo pipefail

cd "$(dirname "$0")/.."
config="${1:-debug}"
flags=()
[[ "$config" == release ]] && flags=(--release)
# Build for the macOS that Info.plist says the app needs. rustc writes it
# as the binary's minos and the cc crate passes it to clang. Unset, rustc
# writes 11.0 and the cc crate builds the native shims for the SDK, so
# clang would not warn about an API macOS 15 lacks.
MACOSX_DEPLOYMENT_TARGET="$(/usr/libexec/PlistBuddy -c "Print :LSMinimumSystemVersion" resources/Info.plist)"
export MACOSX_DEPLOYMENT_TARGET
cargo build -p agent-screen -p agent-screen-colorsync ${flags[@]+"${flags[@]}"}

target="$(cd ../.. && pwd)/target"
../../.github/scripts/check-deployment-target.sh "$target/$config/AgentScreen" "$target/$config/agent-screen-colorsync" >/dev/null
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
plutil -replace CFBundleShortVersionString -string "$version" "$app/Contents/Info.plist"
plutil -replace CFBundleVersion -string "${version/-nightly./.nightly.}" "$app/Contents/Info.plist"
if [[ "$config" != release ]]; then
  plutil -replace CFBundleIdentifier -string app.agentscreen.AgentScreen.dev "$app/Contents/Info.plist"
  plutil -replace CFBundleName -string "Agent Screen Dev" "$app/Contents/Info.plist"
  plutil -replace CFBundleDisplayName -string "Agent Screen Dev" "$app/Contents/Info.plist"
fi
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
cp "$(scripts/scrcpy.sh)" "$app/Contents/Resources/scrcpy-server"
cp resources/scrcpy-LICENSE.txt "$app/Contents/Resources/scrcpy-LICENSE.txt"
cp ../../THIRD_PARTY_NOTICES.md "$app/Contents/Resources/THIRD_PARTY_NOTICES.md"
# Release builds update themselves through Sparkle (ADR 0012). Agent Screen
# isn't sandboxed, so Sparkle's XPC services, which only sandboxed apps
# need, stay out.
if [[ "$config" == release ]]; then
  sparkle="$(scripts/sparkle.sh)"
  mkdir -p "$app/Contents/Frameworks"
  ditto "$sparkle/Sparkle.framework" "$app/Contents/Frameworks/Sparkle.framework"
  rm -rf "$app/Contents/Frameworks/Sparkle.framework/Versions/B/XPCServices"
fi

identity="${AGENTSCREEN_SIGN_IDENTITY:-}"
installed="/Applications/Agent Screen Dev.app"
if [[ -z "$identity" && "$config" == debug && -d "$installed" ]]; then
  if ! identity="$(bash scripts/installed-identity.sh "$installed")"; then
    echo "warning: no matching signing identity for $installed. Replacing it may lose privacy grants." >&2
    identity=""
  fi
fi
if [[ -z "$identity" ]]; then
  identities="$(security find-identity -v -p codesigning)"
  for kind in "Apple Development" "Developer ID Application"; do
    identity="$(awk -F'"' -v kind="$kind" 'index($2, kind) == 1 { print $2; exit }' <<<"$identities")"
    [[ -n "$identity" ]] && break
  done
fi
if [[ -z "$identity" ]]; then
  # An ad-hoc signature changes with every build, and macOS drops the
  # grants of a bundle whose signature it no longer recognizes.
  echo "warning: no signing identity; ad-hoc signing, so privacy grants won't carry over" >&2
fi
# Release builds run under the hardened runtime, as the notarized DMG does,
# so the installed app behaves like the one users download.
options=()
[[ "$config" == release && -n "$identity" ]] && options=(--options runtime)
codesign --force ${options[@]+"${options[@]}"} --sign "${identity:--}" "$app/Contents/MacOS/agent-screen-colorsync" >/dev/null
# Sparkle's parts inside out, then the framework; notarization wants each
# under the hardened runtime with a secure timestamp.
framework="$app/Contents/Frameworks/Sparkle.framework"
if [[ -d "$framework" ]]; then
  nested=("${options[@]+"${options[@]}"}")
  [[ -n "$identity" ]] && nested+=(--timestamp)
  for part in "$framework/Versions/B/Autoupdate" "$framework/Versions/B/Updater.app" "$framework"; do
    codesign --force ${nested[@]+"${nested[@]}"} --sign "${identity:--}" "$part" >/dev/null
  done
fi
codesign --force ${options[@]+"${options[@]}"} --sign "${identity:--}" "$app" >/dev/null
echo "$app (signed: ${identity:-ad-hoc})"
