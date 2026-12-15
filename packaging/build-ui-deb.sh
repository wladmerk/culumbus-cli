#!/usr/bin/env bash
# Builds a .deb with the Slint window (culumbus-ui). Needs dpkg-deb (run it in the Debian build container).
#   packaging/build-ui-deb.sh <version> <amd64|arm64> <binary> <output dir>
set -euo pipefail
ver="${1:?version}"; arch="${2:?amd64|arm64}"; bin="${3:?binary}"; out="${4:?output dir}"
here="$(cd "$(dirname "$0")/.." && pwd)"
mkdir -p "$out"; out="$(cd "$out" && pwd)"
work="$(mktemp -d)"; trap 'rm -rf "$work"' EXIT
glibc="$(objdump -T "$bin" | grep -o 'GLIBC_[0-9.]*' | sed 's/GLIBC_//' | sort -uV | tail -1)"
d="$work/pkg"
install -Dm755 "$bin" "$d/usr/bin/culumbus-ui"
install -Dm644 "$here/packaging/culumbus-ui-512.png" "$d/usr/share/icons/hicolor/512x512/apps/culumbus-ui.png"
install -d "$d/usr/share/applications"
cat > "$d/usr/share/applications/culumbus-ui.desktop" <<DESK
[Desktop Entry]
Type=Application
Name=Culumbus
Comment=Google Drive sync (Slint window)
Exec=culumbus-ui
Icon=culumbus-ui
Categories=Network;FileTransfer;
Terminal=false
DESK
mkdir -p "$d/DEBIAN"
size="$(du -sk "$d/usr" | cut -f1)"
cat > "$d/DEBIAN/control" <<CTL
Package: culumbus-ui
Version: $ver
Section: net
Priority: optional
Architecture: $arch
Depends: libc6 (>= $glibc), libfontconfig1, libfreetype6, libxkbcommon0, libwayland-client0 | libx11-6
Recommends: culumbus
Installed-Size: $size
Maintainer: Wlad Merk <263447476+wladmerk@users.noreply.github.com>
Homepage: https://github.com/wladmerk/culumbus
Description: Culumbus window (Slint trial build)
 Native window for the Culumbus daemon: account strip, folders and pause.
 Talks to the daemon over its local HTTP API, so the culumbus package must run.
CTL
dpkg-deb --root-owner-group --build "$d" "$out/culumbus-ui_${ver}_${arch}.deb" >/dev/null
echo "built: $out/culumbus-ui_${ver}_${arch}.deb"
