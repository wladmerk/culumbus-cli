# gdsync

Двусторонняя синхронизация папок Google Drive с локальными папками (демон + командная строка + веб-интерфейс). Замена Insync для Linux, написана на Rust.

- Google Docs/Sheets/Slides лежат на диске как .docx/.xlsx/.pptx и загружаются обратно в тот же документ.
- Переименования и перемещения, исключённые подпапки, правила игнора (gitignore), журнал, пауза.
- Конфликты: побеждает облако или этот компьютер (настройка), проигравшая копия сохраняется.
- Веб-интерфейс встроен в демон (`gdsync ui`), доступ только локально или через Tailscale.

## Установка

Нужны `git`, `github-cli` (пока репозиторий приватный) и systemd. Готовая программа скачивается из Releases, Rust и компилятор не нужны.

```bash
# Arch Linux
sudo pacman -S --needed git github-cli
# Fedora:  sudo dnf install git gh      Debian/Ubuntu:  sudo apt install git gh

gh auth login                      # репозиторий приватный: войти в GitHub (HTTPS, через браузер)
gh repo clone wladmerk/gdsync
cd gdsync
./install.sh
```

Сборка из исходников (если нужной версии нет в Releases или нужна своя): `./install.sh --build`; тогда нужны `rust` (cargo) и компилятор C (`base-devel` / `gcc` / `build-essential`).

Установщик задаёт вопросы (режим pc/server, ключи Google, папка, политика конфликтов), собирает программу, ставит службу systemd и печатает адрес интерфейса. Без вопросов: `./install.sh --yes --mode server --ui-host имя.tailnet.ts.net`.

### Что нужно на машине и как это устроено

- Для работы: Linux с systemd, `git`, `github-cli` (пока репозиторий приватный). Браузер нужен только для входа в Google. TLS встроен в программу, отдельный OpenSSL не нужен.
- Установщик скачивает готовую программу нужной версии из Releases (`gdsync-vX.Y.Z-x86_64-linux.tar.gz`), проверяет контрольную сумму и ставит в `~/.local/bin`. Собрана на Ubuntu 22.04, подходит для Arch, Fedora и Debian 12 и новее; от системы нужна только libc.
- Если нужного выпуска нет, не x86_64 или указан `--build`, программа собирается из исходников; тогда нужны Rust (`cargo`) и компилятор C (Arch `rust base-devel`, Fedora `cargo gcc`, Debian/Ubuntu `cargo build-essential`).
- Пока репозиторий приватный, на каждой машине нужен `gh auth login`; у публичного репозитория скачивание пойдёт и без него.
- Ограничения: собирается только x86_64 (arm64 пока нет).

### Файлы из корня Drive

Файлы, которые лежат прямо в корне Google Drive (вне папок), включаются одной галочкой «Файлы из корня диска» на экране «Папки» или командой `gdsync root-files on`. Они синхронизируются с файлами прямо в корневой папке программы (`gdsync root set`); подпапки корня эта галочка не трогает.

### Конфликты

Если файл изменён и на компьютере, и в облаке, выигрывает облако (по умолчанию) или этот компьютер: `gdsync config set conflict cloud|local`. Проигравшая версия всегда сохраняется в `~/.local/share/gdsync/conflicts/`. Режим `ask` ничего не решает за вас: спорный файл остаётся нетронутым, пока вы не выберете версию (страница «Журнал», `gdsync conflicts`, `gdsync resolve <файл> --keep cloud|local|both`).

### Значок в трее

Включается в «Настройках» (галочка «Показывать значок») или `gdsync config set tray on`; установщик на компьютере с рабочим столом спросит сам. Галочка: всё синхронизировано; стрелки: идёт синхронизация; пауза; красная метка: проблема или конфликт. Клик открывает интерфейс, в меню есть «Синхронизировать сейчас», «Пауза» и «Выйти из gdsync».

- Цвет значка: по умолчанию чёрно-белый и следует теме рабочего стола (светлый на тёмной панели); настройка `tray-style` (`auto`, `light`, `dark`, `color`) и выбор в «Настройках».
- GNOME: нужно расширение AppIndicator (на Fedora пакет `gnome-shell-extension-appindicator`, на Arch `gnome-shell-extension-appindicator`).
- Hyprland, Sway и другие: панель с модулем tray (waybar). Если сеанс не запускает `graphical-session.target`, добавьте в конфиг композитора `exec-once = gdsync tray`.

## Вход в Google

Нужен OAuth-клиент типа «Desktop app» из Google Cloud Console (подсказка в интерфейсе, экран «Подключение Google»). Ключи и вход у каждого компьютера свои и в репозиторий не попадают.

```bash
gdsync ui          # открыть интерфейс: Подключение Google, затем Папки
```

Или в терминале: `gdsync login --client-file client_secret.json`, затем `gdsync add "Папка на Drive" --to ~/Папка`.

## Обновление и удаление

```bash
gdsync self-update           # git pull + новая версия (из Releases или сборка) + перезапуск службы
./install.sh --uninstall     # убрать службу и программу (настройки остаются; --purge удалит и их)
```

Подробности: `gdsync --help`, `docs/CLI-SPEC.md`.

## Выпуск новой версии (для разработчика)

Поднять `version` в `Cargo.toml`, закоммитить, затем `git tag vX.Y.Z && git push origin master vX.Y.Z`. GitHub Actions соберёт `gdsync` (x86_64 Linux, Ubuntu 22.04) и опубликует его в Releases.
