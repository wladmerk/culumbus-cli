#!/usr/bin/env bash
# Установщик culumbus: собирает программу из этого каталога, ставит её и службу systemd (пользовательскую).
# Запуск:  ./install.sh            (с вопросами)
#          ./install.sh --yes      (без вопросов, ответы по умолчанию и из флагов)
#          ./install.sh --update   (пересобрать и перезапустить, ничего не спрашивая; так работает `culumbus self-update`)
#          ./install.sh --uninstall [--purge]
# Ничего не требует от root и не трогает синхронизируемые папки.
set -euo pipefail

SRC="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PREFIX="${HOME}/.local"
CONF="${XDG_CONFIG_HOME:-$HOME/.config}/culumbus"
YES=0 UPDATE=0 UNINSTALL=0 PURGE=0 NO_SERVICE=0 RUST=0 FORCE_BUILD=0
CLIENT_FILE="" ROOT="" CONFLICT="" MODE="" UIHOST="" TRAY=""

say()  { printf '%s\n' "$*"; }
step() { printf '\n\033[1m==> %s\033[0m\n' "$*"; }
die()  { printf 'Ошибка: %s\n' "$*" >&2; exit 1; }

usage() {
  cat <<'E'
Установщик culumbus

  ./install.sh [параметры]

  --yes               не задавать вопросов (значения по умолчанию или из параметров ниже)
  --client-file ФАЙЛ  JSON-файл ключей Google (Desktop app); без него ключи можно загрузить в веб-интерфейсе
  --root КАТАЛОГ      где будут лежать синхронизируемые папки (по умолчанию ~/GoogleDrive)
  --conflict cloud|local   кто побеждает при конфликте (по умолчанию cloud)
  --mode pc|server    куда ставим: pc (компьютер с рабочим столом) или server (домашний сервер, работает без входа в систему)
  --tray on|off       значок в системном трее (по умолчанию спрашивается на pc с рабочим столом)
  --ui-host ИМЯ       имя, под которым интерфейс открывают по сети (например host.tailnet.ts.net для 'tailscale serve')
  --prefix КАТАЛОГ    куда ставить программу: КАТАЛОГ/bin/culumbus (по умолчанию ~/.local)
  --no-service        не создавать службу systemd
  --build             не скачивать готовую программу, а собрать из исходников (нужны Rust и компилятор C)
  --install-rust      если нет Rust, поставить его через rustup (скачивает скрипт с rustup.rs)
  --update            пересобрать и перезапустить службу, ничего не спрашивая
  --uninstall         убрать службу и программу (настройки и вход остаются)
  --purge             вместе с --uninstall: удалить ещё и ~/.config/culumbus (вход, ключи, база)
  -h, --help          эта справка
E
}

while [ $# -gt 0 ]; do
  case "$1" in
    --yes|-y) YES=1 ;;
    --update) UPDATE=1; YES=1 ;;
    --uninstall) UNINSTALL=1 ;;
    --purge) PURGE=1 ;;
    --no-service) NO_SERVICE=1 ;;
    --install-rust) RUST=1 ;;
    --build) FORCE_BUILD=1 ;;
    --client-file) CLIENT_FILE="${2:?нужен путь к файлу}"; shift ;;
    --mode) MODE="${2:?нужно pc или server}"; shift ;;
    --tray) TRAY="${2:?нужно on или off}"; shift ;;
    --ui-host) UIHOST="${2:?нужно имя}"; shift ;;
    --root) ROOT="${2:?нужен каталог}"; shift ;;
    --conflict) CONFLICT="${2:?нужно cloud или local}"; shift ;;
    --prefix) PREFIX="${2:?нужен каталог}"; shift ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; die "неизвестный параметр: $1" ;;
  esac
  shift
done

BIN="$PREFIX/bin/culumbus"

ask() { # ask "Вопрос" "по умолчанию" -> ответ в $REPLY
  local q="$1" def="${2:-}"
  if [ "$YES" = 1 ] || [ ! -t 0 ]; then REPLY="$def"; return; fi
  read -r -p "$q${def:+ [$def]}: " REPLY || REPLY=""
  REPLY="${REPLY:-$def}"
}
yesno() { # yesno "Вопрос" y|n
  ask "$1 (y/n)" "$2"
  case "$REPLY" in y|Y|yes|д|Д|да) return 0 ;; *) return 1 ;; esac
}

if [ "$UNINSTALL" = 1 ]; then
  step "Удаление"
  TRAYUNIT="$HOME/.config/systemd/user/culumbus-tray.service"
  if [ -f "$TRAYUNIT" ]; then
    systemctl --user disable --now culumbus-tray.service 2>/dev/null || true
    rm -f "$TRAYUNIT"
  fi
  UNIT="$HOME/.config/systemd/user/culumbus.service"
  if [ -f "$UNIT" ]; then
    systemctl --user disable --now culumbus.service 2>/dev/null || true
    rm -f "$UNIT"
    systemctl --user daemon-reload 2>/dev/null || true
  fi
  rm -f "$BIN" "$PREFIX/bin/gdsync"
  say "Программа и служба удалены. Синхронизируемые папки не тронуты."
  if [ "$PURGE" = 1 ]; then
    if [ "$YES" = 1 ] || yesno "Удалить $CONF (вход в Google, ключи, список связей)?" n; then rm -rf "$CONF"; say "Настройки удалены."; fi
  else
    say "Настройки и вход оставлены в $CONF (удалить: ./install.sh --uninstall --purge)."
  fi
  exit 0
fi

[ "$(uname -s)" = Linux ] || die "установщик рассчитан на Linux"
command -v systemctl >/dev/null || { [ "$NO_SERVICE" = 1 ] || die "нужен systemd (или запустите с --no-service и стартуйте 'culumbus daemon' сами)"; }
[ -f "$SRC/Cargo.toml" ] || die "рядом с install.sh нет Cargo.toml: запускайте его из клона репозитория"
if [ -n "$TRAY" ]; then case "$TRAY" in on|off) ;; *) die "--tray: on или off" ;; esac; fi
if [ -n "$MODE" ]; then case "$MODE" in pc|server) ;; *) die "--mode: pc или server" ;; esac; fi
if [ -n "$CONFLICT" ]; then case "$CONFLICT" in cloud|local) ;; *) die "--conflict: cloud или local" ;; esac; fi
if [ -n "$CLIENT_FILE" ]; then [ -r "$CLIENT_FILE" ] || die "не читается файл ключей: $CLIENT_FILE"; fi

# Готовая программа: скачать выпуск с GitHub (быстро, без Rust). Нет выпуска или --build: собрать из исходников.
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$SRC/Cargo.toml" | head -1)"
SLUG="$(git -C "$SRC" remote get-url origin 2>/dev/null | sed -E 's#^(git@github.com:|https://github.com/)##; s#\.git$##')"
SLUG="${SLUG:-wladmerk/culumbus}"
case "$(uname -m)" in
  x86_64) ARCH=x86_64 ;;
  aarch64|arm64) ARCH=aarch64 ;;
  *) ARCH="" ;;
esac
ASSET="culumbus-v$VERSION-$ARCH-linux.tar.gz"
NEWBIN=""

download() {
  [ -n "$ARCH" ] || return 1
  local tmp; tmp="$(mktemp -d)"
  if command -v gh >/dev/null && gh auth status >/dev/null 2>&1; then
    gh release download "v$VERSION" -R "$SLUG" -p "$ASSET" -p "$ASSET.sha256" -D "$tmp" >/dev/null 2>&1 || { rm -rf "$tmp"; return 1; }
  elif command -v curl >/dev/null; then
    local base="https://github.com/$SLUG/releases/download/v$VERSION"
    curl -fsSL -o "$tmp/$ASSET" "$base/$ASSET" && curl -fsSL -o "$tmp/$ASSET.sha256" "$base/$ASSET.sha256" || { rm -rf "$tmp"; return 1; }
  else
    rm -rf "$tmp"; return 1
  fi
  (cd "$tmp" && sha256sum -c "$ASSET.sha256" >/dev/null 2>&1) || { say "Контрольная сумма не совпала, выпуск не используется."; rm -rf "$tmp"; return 1; }
  tar xzf "$tmp/$ASSET" -C "$tmp"
  NEWBIN="$tmp/${ASSET%.tar.gz}/culumbus"
  [ -x "$NEWBIN" ] || return 1
}

build() {
  step "Проверка инструментов"
  export PATH="$HOME/.cargo/bin:$PATH"
  if ! command -v cargo >/dev/null; then
    say "Не найден Rust (cargo)."
    if [ "$RUST" = 1 ] || yesno "Поставить Rust через rustup (скрипт с https://sh.rustup.rs, в ~/.cargo)?" n; then
      command -v curl >/dev/null || die "для rustup нужен curl"
      curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
      export PATH="$HOME/.cargo/bin:$PATH"
    else
      die "поставьте Rust (https://rustup.rs или пакет cargo из вашего дистрибутива) и запустите установщик снова"
    fi
  fi
  command -v cc >/dev/null || die "нужен компилятор C (Fedora: sudo dnf install gcc; Debian/Ubuntu: sudo apt install build-essential; Arch: sudo pacman -S base-devel)"
  say "cargo: $(cargo --version)"
  step "Сборка (первый раз несколько минут)"
  (cd "$SRC" && cargo build --release)
  NEWBIN="$SRC/target/release/culumbus"
}

if [ "$FORCE_BUILD" = 1 ]; then
  build
else
  step "Загрузка готовой программы v$VERSION"
  if download; then
    say "Скачано: $ASSET"
  else
    say "Готового выпуска v$VERSION нет (или нет доступа к GitHub): собираю из исходников."
    say "Для скачивания нужен вход в GitHub: 'gh auth login' (репозиторий приватный)."
    build
  fi
fi

step "Установка программы"
mkdir -p "$PREFIX/bin"
install -m 755 "$NEWBIN" "$BIN"
# Прежнее имя gdsync: новая программа при первом запуске сама переносит настройки, вход и службы (см. src/legacy.rs).
"$BIN" status >/dev/null 2>&1 || true
if [ -e "$PREFIX/bin/gdsync" ] || [ -L "$PREFIX/bin/gdsync" ]; then
  ln -sf culumbus "$PREFIX/bin/gdsync"   # старая команда продолжает работать
fi
mkdir -p "$CONF"
printf '%s\n' "$SRC" > "$CONF/source-dir"
say "Поставлено: $BIN"
case ":$PATH:" in *":$PREFIX/bin:"*) ;; *) say "Внимание: $PREFIX/bin нет в PATH. Добавьте в ~/.bashrc или ~/.zshrc:  export PATH=\"$PREFIX/bin:\$PATH\"" ;; esac

if [ "$UPDATE" = 1 ]; then
  if [ "$NO_SERVICE" = 0 ] && systemctl --user is-enabled culumbus.service >/dev/null 2>&1; then
    step "Перезапуск службы"
    "$BIN" service install
  fi
  "$BIN" --version
  exit 0
fi

step "Настройка"
if [ -z "$CLIENT_FILE" ] && [ ! -f "$CONF/client.json" ]; then
  say "Для входа нужны ключи Google (OAuth-клиент типа «Desktop app», JSON-файл из Google Cloud Console)."
  say "Если файл уже скачан, укажите путь. Если нет, оставьте пустым: ключи можно загрузить позже в веб-интерфейсе."
  ask "Путь к JSON-файлу ключей" ""
  CLIENT_FILE="${REPLY/#\~/$HOME}"
  if [ -n "$CLIENT_FILE" ] && [ ! -r "$CLIENT_FILE" ]; then say "Файл не найден, пропускаю."; CLIENT_FILE=""; fi
fi
if [ -n "$CLIENT_FILE" ]; then "$BIN" login --client-file "$CLIENT_FILE" --no-login && say "Ключи сохранены."; fi

if [ -z "$MODE" ]; then
  say "Куда ставим: pc (обычный компьютер, вы работаете за ним) или server (сервер без экрана, синхронизация должна идти всегда)."
  ask "pc или server" "pc"; MODE="$REPLY"
  case "$MODE" in pc|server) ;; *) say "Не понял ответ, ставлю pc."; MODE=pc ;; esac
fi
say "Режим: $MODE"

if [ -z "$ROOT" ]; then ask "Папка для синхронизируемых каталогов" "$HOME/GoogleDrive"; ROOT="${REPLY/#\~/$HOME}"; fi
"$BIN" root set "$ROOT" >/dev/null && say "Корень: $ROOT"

if [ -z "$CONFLICT" ]; then
  say "При конфликте (файл изменён и здесь, и в облаке) побеждает: cloud (облако) или local (этот компьютер)."
  say "Проигравшая копия всегда сохраняется в ~/.local/share/culumbus/conflicts/."
  ask "Кто побеждает (cloud/local)" "cloud"; CONFLICT="$REPLY"
  case "$CONFLICT" in cloud|local) ;; *) say "Не понял ответ, ставлю cloud."; CONFLICT=cloud ;; esac
fi
"$BIN" config set conflict "$CONFLICT" >/dev/null && say "Конфликты: побеждает $CONFLICT"

if [ "$MODE" = server ]; then
  say "Интерфейс слушает только 127.0.0.1. Со своих устройств его открывают через Tailscale:  tailscale serve --bg 8484"
  if [ -z "$UIHOST" ]; then ask "Имя сервера в Tailscale (например host.tailnet.ts.net), пусто = пропустить" ""; UIHOST="$REPLY"; fi
  if [ -n "$UIHOST" ]; then "$BIN" config set ui-hosts "$UIHOST" >/dev/null && say "Интерфейс разрешён для имени $UIHOST"; fi
fi

if [ -z "$TRAY" ]; then
  TRAY=off
  if [ "$MODE" = pc ] && [ -n "${WAYLAND_DISPLAY:-}${DISPLAY:-}" ] && [ "$NO_SERVICE" = 0 ]; then
    say "Значок в трее показывает состояние (галочка, синхронизация, пауза, красная метка при проблеме) и меню."
    say "GNOME: нужно расширение AppIndicator. Hyprland и подобные: панель с модулем tray (waybar)."
    if yesno "Показывать значок в трее?" y; then TRAY=on; fi
  fi
fi

if [ "$NO_SERVICE" = 0 ]; then
  step "Служба systemd"
  "$BIN" service install
  if [ "$TRAY" = on ]; then "$BIN" config set tray on >/dev/null && say "Значок в трее включён."; fi
  if command -v loginctl >/dev/null && [ "$(loginctl show-user "$USER" -p Linger --value 2>/dev/null)" != yes ]; then
    say "Служба работает, пока вы вошли в систему. Чтобы синхронизация шла и без входа (например, на сервере), нужен linger."
    if yesno "Включить linger (loginctl enable-linger)?" "$([ "$MODE" = server ] && echo y || echo n)"; then loginctl enable-linger "$USER" && say "Linger включён."; fi
  fi
fi

step "Готово"
"$BIN" --version
if [ "$NO_SERVICE" = 0 ]; then
  sleep 2
  say "Веб-интерфейс:  $("$BIN" ui --print 2>/dev/null || echo 'culumbus ui')"
  say "(Ссылка с токеном для входа; потом достаточно команды 'culumbus ui'.)"
fi
say ""
say "Дальше: войдите в Google (в веб-интерфейсе, экран «Подключение Google», или командой 'culumbus login'),"
say "затем выберите папки (экран «Папки» или 'culumbus add ...')."
say "Обновление: 'culumbus self-update'. Удаление: './install.sh --uninstall'."
