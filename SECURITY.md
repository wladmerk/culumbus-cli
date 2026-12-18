# Политика безопасности (culumbus-cli)

## Поддерживаемые версии

Исправления выходят для последнего выпуска и для ветки `master`. Старые версии не поддерживаются: обновитесь до последнего выпуска.

## Как сообщить об уязвимости

Используйте закрытые сообщения об уязвимостях GitHub: страница репозитория, вкладка Security, кнопка Report a vulnerability.

- Не создавайте публичный issue и не выкладывайте подробности эксплойта в публичных комментариях.
- Укажите версию (вывод `culumbus --version`), шаги воспроизведения и последствия.
- Не прикладывайте токены, пароли, содержимое `token.json` и другие секреты.

## Чего ожидать

Проект ведёт один человек, ответ по мере возможности, срок не гарантируется. Исправление и описание выйдут в новом выпуске; при желании укажем автора находки.

## Что важно знать

- Демон слушает только unix-сокеты в `$XDG_RUNTIME_DIR` (права 0600). Постоянного сетевого порта нет; адрес 127.0.0.1 открывается только на время входа в Google.
- Идентификатор и секрет клиента для входа, встроенные в сборки выпусков, относятся к типу Google «приложение для компьютера» и не являются секретом в криптографическом смысле.
- Синхронизация не пишет, не удаляет и не переименовывает файлы через симлинки внутри связанной папки. Проверка идёт перед операцией, поэтому локальный процесс, который успеет подменить каталог симлинком между проверкой и записью, обойдёт её. Известное ограничение.
- `install.sh` берёт контрольную сумму из того же релиза, что и архив: она защищает от повреждения, но не от подмены релиза. Для проверенной установки используйте пакеты deb и rpm из страницы релиза и сверяйте `.sha256` другим путём.
- Функция «Сообщить о проблеме» создаёт ПУБЛИЧНЫЙ issue на GitHub, и только когда пользователь сам нажимает «Отправить». Поэтому отчёты не должны содержать секретов.
- `culumbus update` берёт пакет и `.sha256` из одного релиза `wladmerk/culumbus-desktop`: сумма защищает от повреждения, не от подмены релиза; подпись пакетов пока не проверяется (будущая работа). От подмены ссылок защищают привязка к репозиторию и тегу, проверка метаданных пакета (имя, версия, архитектура), запрет отката и подтверждение с вашим sudo.

---

# Security policy (culumbus-cli)

## Supported versions

Fixes are released for the latest release and for the `master` branch. Older versions are not supported: please update to the latest release.

## How to report a vulnerability

Use GitHub private vulnerability reporting: repository page, Security tab, Report a vulnerability.

- Do not open a public issue or post exploit details in public comments.
- Include the version (output of `culumbus --version`), steps to reproduce and the impact.
- Do not attach tokens, passwords, the contents of `token.json` or other secrets.

## What to expect

The project is maintained by one person. Replies are best effort with no fixed SLA. The fix and its description ship in a new release; we can credit the reporter if you wish.

## Scope notes

- The daemon listens only on unix sockets in `$XDG_RUNTIME_DIR` (mode 0600). There is no permanent network port; 127.0.0.1 is opened only during Google sign-in.
- The sign-in client id and secret embedded in release builds belong to a Google "desktop app" client and are not a secret in the cryptographic sense.
- Sync never writes, deletes or renames through a symlink inside a linked folder. The check runs before the operation, so a local process that swaps a directory for a symlink between the check and the write can bypass it. Known limitation.
- `install.sh` takes the checksum from the same release as the archive: it protects against corruption, not against a tampered release. For a verified install use the deb or rpm packages and check the `.sha256` through another channel.
- The "report a problem" feature creates a PUBLIC GitHub issue, and only when the user clicks send. Reports must therefore not contain secrets.
- `culumbus update` takes the package and its `.sha256` from the same release of `wladmerk/culumbus-desktop`: the checksum protects against corruption, not against a tampered release; package signatures are not checked yet (future work). Link tampering is countered by pinning the repository and tag, checking the package metadata (name, version, architecture), refusing downgrades and your sudo confirmation.
