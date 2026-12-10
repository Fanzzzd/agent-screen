#!/usr/bin/env bash
# Build AgentScreen-<version>.dmg and its Homebrew cask for a GitHub release.
#
# Usage: scripts/release.sh
#
# Signs with a Developer ID Application identity under the hardened
# runtime, then notarizes and staples the DMG. Notarization takes an App
# Store Connect API key: NOTARY_KEY (the .p8 file), NOTARY_KEY_ID and
# NOTARY_ISSUER, as CI passes them, or one stored once under a keychain
# profile:
#
#   xcrun notarytool store-credentials agent-screen \
#     --key <AuthKey_ID.p8> --key-id <ID> --issuer <issuer id>
#
# NOTARY_PROFILE picks another profile name. NOTARIZE=0 skips it, for a
# local build no one downloads.
#
# The DMG is also the update Sparkle downloads (ADR 0012): appcast.xml,
# beside it, describes it, signed with the EdDSA key whose public half is
# SUPublicEDKey in Info.plist. SPARKLE_ED_KEY holds the private key, as CI
# passes it, or SPARKLE_ED_KEY_FILE a file with it. Without either the
# appcast is left out, for a local build.
#
# A Nightly build (nightly.yml) sets AGENTSCREEN_CHANNEL=nightly and
# AGENTSCREEN_VERSION=X.Y.Z-nightly.YYYYMMDD.N
# (.github/scripts/nightly-version.sh). The app then calls itself that
# version, CFBundleVersion and the feed carry it with ".nightly." (Sparkle
# ignores everything from a '-' on), the DMG and appcast point at the
# AGENTSCREEN_RELEASE_TAG release ("nightly"), AGENTSCREEN_STABLE_APPCAST,
# the latest release's appcast.xml, adds that release to the feed, and no
# cask is written. Unset, the build is the release of Cargo.toml's
# version, as before.
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT="$(cd ../.. && pwd)"
target="$ROOT/target"
channel="${AGENTSCREEN_CHANNEL:-stable}"
case "$channel" in
  stable)
    if [[ -n "${AGENTSCREEN_VERSION:-}" ]]; then
      echo "error: AGENTSCREEN_VERSION is for AGENTSCREEN_CHANNEL=nightly; a release takes Cargo.toml's version" >&2
      exit 1
    fi
    version="$(awk -F'"' '/^version/ { print $2; exit }' Cargo.toml)"
    tag="${AGENTSCREEN_RELEASE_TAG:-v$version}"
    ;;
  nightly)
    version="${AGENTSCREEN_VERSION:-}"
    if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+-nightly\.[0-9]{8}\.[0-9]+$ ]]; then
      echo "error: AGENTSCREEN_CHANNEL=nightly needs AGENTSCREEN_VERSION=X.Y.Z-nightly.YYYYMMDD.N, not '$version'" >&2
      exit 1
    fi
    # bundle.sh and the crates' build scripts read it.
    export AGENTSCREEN_VERSION="$version"
    tag="${AGENTSCREEN_RELEASE_TAG:-nightly}"
    ;;
  *)
    echo "error: AGENTSCREEN_CHANNEL is stable or nightly, not '$channel'" >&2
    exit 1
    ;;
esac
# What Sparkle compares: no '-'.
bundle_version="${version/-nightly./.nightly.}"
profile="${NOTARY_PROFILE:-agent-screen}"
# The macOS the app needs: bundle.sh builds for it, and the appcast tells
# older Macs to skip the update.
minimum="$(/usr/libexec/PlistBuddy -c "Print :LSMinimumSystemVersion" resources/Info.plist)"
if [[ -z "$minimum" ]]; then
  echo "error: resources/Info.plist has no LSMinimumSystemVersion" >&2
  exit 1
fi
export MACOSX_DEPLOYMENT_TARGET="$minimum"

if [[ -n "${AGENTSCREEN_SIGN_IDENTITY:-}" ]]; then
  identity="$AGENTSCREEN_SIGN_IDENTITY"
else
  identities="$(security find-identity -v -p codesigning)"
  identity="$(awk -F'"' 'index($2, "Developer ID Application") == 1 { print $2; exit }' <<<"$identities")"
fi
if [[ -z "$identity" || "$identity" == "-" ]]; then
  echo "error: no Developer ID Application identity; notarization needs one" >&2
  exit 1
fi
echo "release.sh: signing with identity: $identity"

if [[ -n "${NOTARY_KEY_ID:-}" ]]; then
  notary=(--key "$NOTARY_KEY" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER")
else
  notary=(--keychain-profile "$profile")
fi
if [[ "${NOTARIZE:-1}" != 0 ]] && ! check="$(xcrun notarytool history "${notary[@]}" 2>&1)"; then
  echo "error: notarytool refused the credentials; see the top of $0" >&2
  # notarytool's own message says why: a revoked key, an expired
  # membership, or an agreement waiting in App Store Connect.
  echo "$check" >&2
  exit 1
fi

AGENTSCREEN_LOCAL_INSTALL=0 \
AGENTSCREEN_REQUIRE_SIGNING=1 \
AGENTSCREEN_SIGN_IDENTITY="$identity" \
scripts/bundle.sh release
app="$target/Agent Screen.app"
plist="$app/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $version" "$plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleVersion $bundle_version" "$plist"
plutil -lint "$plist"
# Ensure production release bundles always ship with Sparkle intact.
if [[ ! -d "$app/Contents/Frameworks/Sparkle.framework" ]]; then
  echo "error: release bundle is missing Sparkle.framework" >&2
  exit 1
fi
if [[ "$(plutil -extract SUEnableAutomaticChecks raw "$plist")" != true ]] ||
   [[ "$(plutil -extract SUAutomaticallyUpdate raw "$plist")" != true ]] ||
   [[ -z "$(plutil -extract SUFeedURL raw "$plist")" ]]; then
  echo "error: release bundle Info.plist is missing production Sparkle configuration" >&2
  exit 1
fi
# Notarization wants the hardened runtime and a secure timestamp.
codesign --force --options runtime --timestamp --entitlements "$ROOT/apps/macos/resources/AgentScreen.entitlements" --sign "$identity" "$app"
codesign --verify --deep --strict "$app"
codesign --verify --strict "$app/Contents/MacOS/agent-screen-colorsync"
codesign --verify --strict "$app/Contents/MacOS/adb"
entitlements_xml="$(codesign -d --entitlements - --xml "$app")"
cam_entitlement="$(printf '%s' "$entitlements_xml" | plutil -extract 'com\.apple\.security\.device\.camera' raw -)"
if [[ "$cam_entitlement" != true ]]; then
  echo "error: release bundle is missing com.apple.security.device.camera=true entitlement (got '$cam_entitlement')" >&2
  exit 1
fi

dmg="$target/AgentScreen-$version.dmg"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
ditto "$app" "$stage/Agent Screen.app"
ln -s /Applications "$stage/Applications"
rm -f "$dmg"
hdiutil create -quiet -volname "Agent Screen" -srcfolder "$stage" -format UDZO -fs HFS+ "$dmg"
codesign --force --timestamp --sign "$identity" "$dmg"

if [[ "${NOTARIZE:-1}" != 0 ]]; then
  xcrun notarytool submit "$dmg" "${notary[@]}" --wait
  xcrun stapler staple "$dmg"
  spctl --assess --type open --context context:primary-signature --verbose "$dmg"
fi
sha="$(shasum -a 256 "$dmg" | cut -d' ' -f1)"
repo="${AGENTSCREEN_REPO:-fanzzzd/agent-screen}"

# The update feed: the latest release's appcast.xml names this DMG.
appcast="$target/appcast.xml"
rm -f "$appcast"
key_file="${SPARKLE_ED_KEY_FILE:-}"
if [[ -z "$key_file" && -n "${SPARKLE_ED_KEY:-}" ]]; then
  key_file="$(mktemp)"
  printf '%s\n' "$SPARKLE_ED_KEY" >"$key_file"
  trap 'rm -rf "$stage" "$key_file"' EXIT
fi
if [[ -n "$key_file" ]]; then
  # A key from another pair signs updates every installed app rejects.
  ../../.github/scripts/check-sparkle-key.sh "$key_file" "$plist"
  sparkle="$(scripts/sparkle.sh)"
  signature="$("$sparkle/bin/sign_update" --ed-key-file "$key_file" "$dmg")"
  scripts/appcast.sh "$version" "$bundle_version" "$minimum" \
    "https://github.com/$repo/releases/tag/$tag" \
    "${AGENTSCREEN_UPDATE_URL:-https://github.com/$repo/releases/download/$tag/AgentScreen-$version.dmg}" \
    "$signature" ${AGENTSCREEN_STABLE_APPCAST:+"$AGENTSCREEN_STABLE_APPCAST"} >"$appcast"
  echo "$appcast"
else
  echo "warning: no SPARKLE_ED_KEY or SPARKLE_ED_KEY_FILE; no appcast.xml" >&2
fi

if [[ "$channel" == nightly ]]; then
  # The tap installs releases only.
  echo "$dmg"
  exit 0
fi

# The Homebrew cask for this release, for a tap repo's Casks folder.
cask="$target/agent-screen.rb"
cat >"$cask" <<CASK
cask "agent-screen" do
  version "$version"
  sha256 "$sha"

  url "https://github.com/$repo/releases/download/v#{version}/AgentScreen-#{version}.dmg"
  name "Agent Screen"
  desc "Virtual displays for AI agents, so they work without taking your mouse"
  homepage "https://agentscreen.app"

  depends_on macos: :sequoia

  livecheck do
    url :url
    strategy :github_latest
  end

  # Agent Screen updates itself (Sparkle), and brew leaves it to.
  auto_updates true

  app "Agent Screen.app"

  uninstall quit: "app.agentscreen.AgentScreen"

  zap trash: [
    "~/Library/Application Support/Agent Screen",
    "~/Library/Logs/Agent Screen",
  ]
end
CASK
echo "$dmg"
echo "$cask (sha256 $sha)"
