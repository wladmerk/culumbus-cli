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
