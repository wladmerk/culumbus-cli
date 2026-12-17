#!/usr/bin/env bash
# Собирает .deb и .rpm из готового бинарника culumbus (терминальная установка: демон, CLI, веб-интерфейс, значок в трее).
# Окно на Tauri поставляется отдельно (AppImage). Нужны dpkg-deb и rpmbuild.
#   packaging/build-packages.sh <версия> <архитектура: x86_64|aarch64> <бинарник> <каталог-вывода> [culumbus-ui]
# Необязательный пятый аргумент: бинарь окна Slint (culumbus-ui); тогда в пакеты добавляются окно, ярлык, иконка и зависимости.
# Пользовательская служба демона (/usr/lib/systemd/user/culumbus.service) ставится всегда и включается глобально
# (systemctl --global enable) скриптами установки (deb: packaging/debian/postinst, rpm: %post): стартует при следующем входе
# пользователя в систему или сразу командой `systemctl --user start culumbus`.
# Встроенный OAuth-клиент Google (вход без своих ключей): бинарники для пакетов собирать с экспортированными
#   CULUMBUS_GOOGLE_CLIENT_ID и CULUMBUS_GOOGLE_CLIENT_SECRET (`cargo build --release`); значения в репозиторий не кладут.
#   Без них сборка обычная: пользователю нужны свои ключи (client.json). Этот скрипт только упаковывает готовый бинарник.
set -euo pipefail
ver="${1:?version}"; arch="${2:?x86_64|aarch64}"; bin="${3:?binary}"; out="${4:?output dir}"; ui="${5:-}"
case "$arch" in
  x86_64) deb_arch=amd64 ;;
  aarch64) deb_arch=arm64 ;;
  *) echo "unknown architecture: $arch" >&2; exit 1 ;;
esac
ver="${ver#v}"
if [ "${CULUMBUS_GOOGLE_CLIENT_ID:+1}" != "${CULUMBUS_GOOGLE_CLIENT_SECRET:+1}" ]; then
  echo "warning: only one of CULUMBUS_GOOGLE_CLIENT_ID / CULUMBUS_GOOGLE_CLIENT_SECRET is set; a binary built in this environment has no built-in Google client" >&2
fi
here="$(cd "$(dirname "$0")/.." && pwd)"
mkdir -p "$out"; out="$(cd "$out" && pwd)"
work="$(mktemp -d)"; trap 'rm -rf "$work"' EXIT
# glibc floor: daemon default, raised to what the window binary really needs
glibc=2.35
if [ -n "$ui" ]; then
  [ -f "$ui" ] || { echo "no such ui binary: $ui" >&2; exit 1; }
  need="$(objdump -T "$ui" | grep -o 'GLIBC_[0-9.]*' | sed 's/GLIBC_//' | sort -uV | tail -1 || true)"
  need="${need:-2.35}"
  glibc="$(printf '%s\n%s\n' "$glibc" "$need" | sort -V | tail -1)"
fi
summary="Two-way sync of Google Drive folders with local folders"
desc="Culumbus keeps Google Drive folders and local folders in sync. It runs as a background daemon with a
command line client, a built-in web interface on 127.0.0.1 and an optional system tray icon."

# ---- deb ----
d="$work/deb"
install -Dm755 "$bin" "$d/usr/bin/culumbus"
install -Dm644 "$here/README.md" "$d/usr/share/doc/culumbus/README.md"
install -Dm644 "$here/packaging/culumbus.service" "$d/usr/lib/systemd/user/culumbus.service"
deb_deps="libc6 (>= 2.35)"
if [ -n "$ui" ]; then
  install -Dm755 "$ui" "$d/usr/bin/culumbus-ui"
  install -Dm644 "$here/packaging/culumbus-ui.desktop" "$d/usr/share/applications/culumbus-ui.desktop"
  install -Dm644 "$here/packaging/culumbus-ui-512.png" "$d/usr/share/icons/hicolor/512x512/apps/culumbus-ui.png"
  # winit loads these through dlopen, so ldd does not see them: list them explicitly
  deb_deps="libc6 (>= $glibc), libfontconfig1, libfreetype6, libxkbcommon0, libwayland-client0 | libx11-6, libxcursor1, libxi6, libxrandr2, libxkbcommon-x11-0, libgl1, libegl1"
fi
mkdir -p "$d/DEBIAN"
install -Dm755 "$here/packaging/debian/postinst" "$d/DEBIAN/postinst"
install -Dm755 "$here/packaging/debian/prerm" "$d/DEBIAN/prerm"
size="$(du -sk "$d/usr" | cut -f1)"
{
  echo "Package: culumbus"
  echo "Version: $ver"
  echo "Section: net"
  echo "Priority: optional"
  echo "Architecture: $deb_arch"
  echo "Depends: $deb_deps"
  if [ -n "$ui" ]; then echo "Replaces: culumbus-ui"; echo "Conflicts: culumbus-ui"; fi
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
cp "$here/packaging/culumbus.service" "$r/SOURCES/culumbus.service"
rpm_req="Requires:       glibc >= 2.35"
ui_install=""; ui_files=""
if [ -n "$ui" ]; then
  cp "$ui" "$r/SOURCES/culumbus-ui"
  cp "$here/packaging/culumbus-ui.desktop" "$here/packaging/culumbus-ui-512.png" "$r/SOURCES/"
  rpm_req="Requires:       glibc >= $glibc
Requires:       fontconfig
Requires:       freetype
Requires:       libxkbcommon
Requires:       libwayland-client
Requires:       libXcursor
Requires:       libXi
Requires:       libXrandr
Requires:       libxkbcommon-x11
Requires:       mesa-libGL
Requires:       mesa-libEGL
Obsoletes:      culumbus-ui"
  ui_install='install -Dm755 %{_sourcedir}/culumbus-ui %{buildroot}%{_bindir}/culumbus-ui
install -Dm644 %{_sourcedir}/culumbus-ui.desktop %{buildroot}%{_datadir}/applications/culumbus-ui.desktop
install -Dm644 %{_sourcedir}/culumbus-ui-512.png %{buildroot}%{_datadir}/icons/hicolor/512x512/apps/culumbus-ui.png'
  ui_files='%{_bindir}/culumbus-ui
%{_datadir}/applications/culumbus-ui.desktop
%{_datadir}/icons/hicolor/512x512/apps/culumbus-ui.png'
fi
cat > "$r/SPECS/culumbus.spec" <<SPEC
Name:           culumbus
Version:        $ver
Release:        1
Summary:        $summary
License:        Proprietary
URL:            https://github.com/wladmerk/culumbus
AutoReqProv:    no
$rpm_req
%global debug_package %{nil}
%global __os_install_post %{nil}

%description
$desc

%install
install -Dm755 %{_sourcedir}/culumbus %{buildroot}%{_bindir}/culumbus
install -Dm644 %{_sourcedir}/README.md %{buildroot}%{_docdir}/culumbus/README.md
install -Dm644 %{_sourcedir}/culumbus.service %{buildroot}/usr/lib/systemd/user/culumbus.service
$ui_install

%post
systemctl --global enable culumbus.service >/dev/null 2>&1 || :

%preun
if [ \$1 -eq 0 ]; then
  systemctl --global disable culumbus.service >/dev/null 2>&1 || :
fi

%files
%{_bindir}/culumbus
/usr/lib/systemd/user/culumbus.service
$ui_files
%doc %{_docdir}/culumbus/README.md
SPEC
rpmbuild --quiet --target "$arch" --define "_topdir $r" -bb "$r/SPECS/culumbus.spec"
cp "$r/RPMS/$arch/culumbus-$ver-1.$arch.rpm" "$out/"
echo "built: $(ls "$out" | grep -E "culumbus[_-]$ver" | tr '\n' ' ')"
