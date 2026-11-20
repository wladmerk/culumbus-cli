#!/usr/bin/env bash
# Собирает .deb и .rpm из готового бинарника culumbus (терминальная установка: демон, CLI, веб-интерфейс, значок в трее).
# Окно на Tauri поставляется отдельно (AppImage). Нужны dpkg-deb и rpmbuild.
#   packaging/build-packages.sh <версия> <архитектура: x86_64|aarch64> <бинарник> <каталог-вывода>
set -euo pipefail
ver="${1:?version}"; arch="${2:?x86_64|aarch64}"; bin="${3:?binary}"; out="${4:?output dir}"
case "$arch" in
  x86_64) deb_arch=amd64 ;;
  aarch64) deb_arch=arm64 ;;
  *) echo "unknown architecture: $arch" >&2; exit 1 ;;
esac
ver="${ver#v}"
here="$(cd "$(dirname "$0")/.." && pwd)"
mkdir -p "$out"; out="$(cd "$out" && pwd)"
work="$(mktemp -d)"; trap 'rm -rf "$work"' EXIT
summary="Two-way sync of Google Drive folders with local folders"
desc="Culumbus keeps Google Drive folders and local folders in sync. It runs as a background daemon with a
command line client, a built-in web interface on 127.0.0.1 and an optional system tray icon."

# ---- deb ----
d="$work/deb"
install -Dm755 "$bin" "$d/usr/bin/culumbus"
install -Dm644 "$here/README.md" "$d/usr/share/doc/culumbus/README.md"
mkdir -p "$d/DEBIAN"
size="$(du -sk "$d/usr" | cut -f1)"
{
  echo "Package: culumbus"
  echo "Version: $ver"
  echo "Section: net"
  echo "Priority: optional"
  echo "Architecture: $deb_arch"
  echo "Depends: libc6 (>= 2.35)"
  echo "Installed-Size: $size"
  echo "Maintainer: Wlad Merk <263447476+wladmerk@users.noreply.github.com>"
  echo "Homepage: https://github.com/wladmerk/culumbus"
  echo "Description: $summary"
  echo "$desc" | sed 's/^/ /; s/^ $/ ./'
} > "$d/DEBIAN/control"
dpkg-deb --root-owner-group --build "$d" "$out/culumbus_${ver}_${deb_arch}.deb" >/dev/null

# ---- rpm ----
r="$work/rpm"; mkdir -p "$r"/{BUILD,RPMS,SOURCES,SPECS,SRPMS}
cp "$bin" "$r/SOURCES/culumbus"; cp "$here/README.md" "$r/SOURCES/README.md"
cat > "$r/SPECS/culumbus.spec" <<SPEC
Name:           culumbus
Version:        $ver
Release:        1
Summary:        $summary
License:        Proprietary
URL:            https://github.com/wladmerk/culumbus
AutoReqProv:    no
Requires:       glibc >= 2.35
%global debug_package %{nil}
%global __os_install_post %{nil}

%description
$desc

%install
install -Dm755 %{_sourcedir}/culumbus %{buildroot}%{_bindir}/culumbus
install -Dm644 %{_sourcedir}/README.md %{buildroot}%{_docdir}/culumbus/README.md

%files
%{_bindir}/culumbus
%doc %{_docdir}/culumbus/README.md
SPEC
rpmbuild --quiet --target "$arch" --define "_topdir $r" -bb "$r/SPECS/culumbus.spec"
cp "$r/RPMS/$arch/culumbus-$ver-1.$arch.rpm" "$out/"
echo "built: $(ls "$out" | grep -E "culumbus[_-]$ver" | tr '\n' ' ')"
