# Culumbus: памятка для разработчика и агентов

Culumbus: двусторонняя синхронизация папок Google Drive с локальными папками на Linux. Демон (`culumbus daemon`), CLI (`culumbus …`), значок в трее (`culumbus tray`), окно на Slint (`ui-slint/`). Замена Insync, написана на Rust. Лицензия: см. `LICENSE` и `README.md`.

## Устройство в двух словах
- Демон слушает два unix-сокета: `culumbus.sock` (команды CLI) и `culumbus-ui.sock` (JSON-API для окна, права 0600, без токена). Постоянного сетевого порта нет; вход в Google открывает порт 127.0.0.1 только на время входа.
- Окно `ui-slint/` не зависит от крейта `culumbus`: оно только клиент API по сокету.
- Подробное описание: `docs/CLI-SPEC.md` (разделы и дописки по версиям), `docs/SECURITY-REVIEW.md`, `docs/PROVIDERS.md`.

## Сборка и проверка
- Ядро: `cargo build --offline`, `cargo test --offline`. Окно: `cd ui-slint && cargo build --offline && cargo test --offline`.
- Пакеты: `packaging/build-packages.sh <версия> <arch> <бинарь демона> <каталог> [<бинарь окна>]`. deb собирать в контейнере `debian:13` (glibc), иначе пакет не поставится на Debian 13.
- Проверка без настоящего демона: временный `HOME`, `XDG_RUNTIME_DIR` и `CULUMBUS_DIR`; остановка `culumbus stop` с теми же переменными. Не использовать `pkill`.
- В тестах: не вызывать `set_var` (общий процесс), временные каталоги называть уникально, сеть не использовать.

## Карта кода
- `src/main.rs`, `src/cli/`: точка входа и команды (clap).
- `src/sync.rs` (проход связи), `src/engine.rs` (решения), `src/state.rs` (база, миграции), `src/config.rs`, `src/scan.rs`, `src/tree.rs`, `src/drive.rs`, `src/push.rs`, `src/apply.rs`: ядро синхронизации.
- `src/daemon.rs`, `src/watch.rs`, `src/tray.rs`, `src/desktop.rs`: демон, слежение за файлами, значок, службы.
- `src/web/`: API окна по сокету и вход в Google.
- `src/report.rs`, `src/crash.rs`, `src/legacy.rs`.

## Правила
- Комментарии в коде и вывод CLI на английском; документы и интерфейс окна на русском.
- Коммиты небольшие, тесты зелёные до коммита. Номер в `Cargo.toml` меняется только вместе с тегом выпуска.
- Тег и выпуск только по решению владельца проекта.
- Перед необратимым (удаление данных, перезапись, push тега) подтверждать.
