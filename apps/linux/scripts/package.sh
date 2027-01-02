#!/usr/bin/env bash
# Usage: package.sh [version] [prebuilt binary] [output directory]
set -euo pipefail

root=$(cd "$(dirname "$0")/../../.." && pwd)
cd "$root"
version=${1:-${AGENTSCREEN_VERSION:-$(awk -F'"' '/^version/ {print $2; exit}' apps/linux/Cargo.toml)}}
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-nightly\.[0-9]+\.[0-9]+)?$ ]] || exit 2
[[ "$(dpkg --print-architecture)" == amd64 ]] || { echo "Requires amd64" >&2; exit 1; }
if [[ -z "${2:-}" ]]; then
  AGENTSCREEN_VERSION="$version" cargo build --release --locked -p agent-screen-linux
fi
binary=${2:-"${CARGO_TARGET_DIR:-target}/release/agent-screen-linux"}
binary=$(realpath "$binary")
mkdir -p "${3:-dist}"
dist=$(realpath "${3:-dist}")
name="AgentScreen-$version-linux-x86_64"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
archive="$work/$name"
deb="$work/package"
doc="$deb/usr/share/doc/agent-screen"
mkdir -p "$archive" "$doc" "$deb/DEBIAN" "$work/debian"
install -m755 "$binary" "$archive/agent-screen-linux"
install -m755 apps/linux/scripts/install-desktop.sh "$archive/"
install -m644 apps/linux/resources/agent-screen.desktop "$archive/"
install -m644 crates/ui/assets/app-icon.png "$archive/agent-screen.png"
install -m644 LICENSE THIRD_PARTY_NOTICES.md apps/macos/resources/webpki-roots-LICENSE.txt docs/linux.md "$doc/"
cp "$doc/"* "$archive/"
tar -C "$work" -czf "$dist/$name.tar.gz" "$name"

install -Dm755 "$binary" "$deb/usr/bin/agent-screen-linux"
install -Dm644 "$archive/agent-screen.desktop" "$deb/usr/share/applications/agent-screen.desktop"
install -Dm644 "$archive/agent-screen.png" "$deb/usr/share/icons/hicolor/256x256/apps/agent-screen.png"
cd "$work"
printf 'Source: agent-screen\n\nPackage: agent-screen\nArchitecture: amd64\n' > debian/control
deps=$(dpkg-shlibdeps -O package/usr/bin/agent-screen-linux)
[[ "$deps" == shlibs:Depends=*libc6* ]]
# Debian sorts a tilde before the corresponding stable release.
cat > "$deb/DEBIAN/control" <<EOF
Package: agent-screen
Version: ${version/-nightly./\~nightly.}
Architecture: amd64
Maintainer: Agent Screen <noreply@github.com>
Section: utils
Priority: optional
Depends: sway, xwayland, dbus, at-spi2-core, wl-clipboard, x11-utils, libvulkan1, libxkbcommon-x11-0, ${deps#shlibs:Depends=}
Description: Isolated desktops for AI agents
EOF
dpkg-deb --root-owner-group -Zgzip --build "$deb" "$dist/$name.deb"

cd "$dist"
for file in "$name.tar.gz" "$name.deb"; do
  sha256sum "$file" > "$file.sha256"
  sha256sum -c "$file.sha256"
done
mkdir "$work/test"
tar -xzf "$name.tar.gz" -C "$work/test"
dpkg-deb -x "$name.deb" "$work/test/deb"
for dir in "$work/test/$name" "$work/test/deb/usr/bin"; do
  test "$("$dir/agent-screen-linux" --version)" = "agent-screen-linux $version"
done
HOME="$work/home" XDG_DATA_HOME="$work/data" "$work/test/$name/install-desktop.sh"
cmp "$binary" "$work/home/.local/bin/agent-screen-linux"
