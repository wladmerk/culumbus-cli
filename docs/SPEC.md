# SPEC v2: синхронизация Google Drive на Rust + интерфейс GTK 4

Метки:
- **[наблюдение]**: видел у Insync 3.9.11.60043 на аккаунте пользователя. Подробности в `OBSERVATIONS.md`..`OBSERVATIONS-5.md`. Это вывод команд, который пользователь вставил в чат, а не записи evidence ledger.
- **[решение]**: наше решение, Insync так не делает или не проверено.
- **[проверить]**: взято из общих знаний о Drive API, сверить с документацией или тестовым аккаунтом.

Clean room: код, client id и серверы Insync не используются. Берётся наблюдаемое поведение и публичный Drive API v3.

## 1. Границы
- Только Google Drive. Один или несколько аккаунтов.
- Двусторонняя синхронизация, затем выборочная синхронизация папок.
- Google-документы: режимы `office` (docx/xlsx/pptx), `opendocument` (odt/ods/odp), `none` (запасной, см. п. 5).
- Игнор-правила в синтаксисе gitignore.
- Демон без интерфейса и интерфейс GTK 4 (libadwaita).
- Вне границ: OneDrive, Dropbox, общий доступ, резервное копирование папок, Twos.

## 2. Что известно об Insync [наблюдение]
- Публичный Drive API v3 напрямую (`drive/v3`, `upload/drive/v3`, `batch/drive/v3`), scope `auth/drive` и `auth/drive.appdata`. Вход через `connect.insynchq.com` (не проверено, не используем).
- База SQLite на аккаунт: `nodes` (общее дерево) + `fs_items` (локальный снимок) + `cl_items` (облачный снимок) + `sync_choices` + `sync_prefs`. Облако кэшируется шире выбранных папок, выбор держится флагом на узле.
- Настройка формата документов (`EXPORT_OPTION`): `"MS_OFFICE"`, `"OPEN_DOCUMENT"`, третий вариант «без конвертации». Меняется в настройках кнопкой Apply, без диалога. Смена: все G-узлы перекачиваются под новым расширением, `cl_id` тот же, старые файлы удаляются без корзины. Обратимо. Меню блокируется на время прохода.
- G (Google-формат): в облаке нет ни хеша, ни размера (`cl_size` заглушка). mtime файла = `modifiedTime` из Drive с точностью до мс, и после загрузки, и после скачивания. Байты экспорта от раза к разу разные.
- B (обычный файл): настоящие `size` и `md5`, mtime остаётся локальным.
- Тип определяется только по `mimeType` (`application/vnd.google-apps.*`), не по расширению. Загруженный в Drive `.docx` при включённой конвертации на стороне Drive становится G.
- Rename и move: тот же узел, тот же `cl_id`, меняются имя и `parent_id`.
- Удаление: локальное → корзина Drive; облачное → системная корзина (FreeDesktop Trash); без вопросов.
- Конфликт: четыре вида (`LOCAL_EDIT_CLOUD_EDIT`, `LOCAL_EDIT_CLOUD_DELETE`, `LOCAL_EDIT_UNSYNC`, `LOCAL_DELETE_CLOUD_EDIT`), по умолчанию `ALWAYS_ASK`. Диалог: «сохранить локальное и загрузить» или «сохранить облачное и скачать», подтверждение «один раз» или «по умолчанию для вида». Варианта «обе» нет. Облачная правка при выборе локальной пропала без копии. После загрузки локальный файл заменяется экспортом из Google.
- Локальная правка редактором приходит как rename временного файла поверх, поэтому inode меняется.
- Повторное сохранение документа не создаёт эха: через пять минут покоя ничего не менялось.

## 3. Вход
- OAuth 2.0 для установленного приложения: свой Desktop client id, PKCE (S256), loopback `127.0.0.1:<случайный порт>`, открывается системный браузер. [проверить: актуальные требования Google]
- Scope: `https://www.googleapis.com/auth/drive`. Он ограниченный (restricted): без проверки приложения Google показывает предупреждение, а refresh token в режиме Testing живёт 7 дней. Для личного использования приложение переводится в «In production», проверка не нужна, но остаётся предупреждение. [проверить]
- Refresh token в Secret Service (крейт `keyring`), в БД не пишется. `invalid_grant` → состояние аккаунта `needs_reauth`, синхронизация приостановлена, интерфейс предлагает войти заново.
- Client id создаёт сам пользователь один раз в Google Cloud Console (Desktop app) и вносит в настройки. Решение пока не подтверждено (см. п. 10).

## 4. Клиент Drive (`reqwest`)
- Список: `files.list` (`fields`, `pageSize` 1000, `corpora=user`). Изменения: `changes.getStartPageToken`, затем `changes.list` (`page_token` в `accounts`).
- Загрузка файла: `files.get alt=media`. Экспорт G: `files.export` с MIME формата (office: `application/vnd.openxmlformats-officedocument.wordprocessingml.document`, `...spreadsheetml.sheet`, `...presentationml.presentation`; opendocument: `application/vnd.oasis.opendocument.text`, `...spreadsheet`, `...presentation`). Лимит размера экспорта около 10 МБ. [проверить]
- Выгрузка: resumable upload (`uploadType=resumable`), сессия в таблице `uploads`, продолжение по `Content-Range`. [проверить: срок жизни сессии]
- Выгрузка в существующий G-документ: `files.update` с телом `docx`/`odt` на тот же `fileId`. Insync так делает, сохраняя `cl_id`. [проверить на тестовом аккаунте: что именно Drive делает с форматированием]
- После выгрузки читать `modifiedTime`, `version`, `md5Checksum` из ответа и писать в `cl_items`.
- Повторы с экспоненциальной задержкой: 429, 5xx, 403 с причиной `rateLimitExceeded`/`userRateLimitExceeded`. Квота выгрузки 750 ГБ в сутки. [проверить]
- Удаление: `files.update {trashed:true}`. Навсегда не удалять.

## 5. Документы и режимы
- `doc_mode ∈ {office, opendocument, none}` в `accounts`. Обычная настройка, без триггера-запрета. [решение; у Insync смена возможна]
- `office`/`opendocument`: G-файл лежит на диске как `<имя>.<расширение>` по таблице MIME. Нет двух узлов на один файл. Имя на диске собирается из `cl_items.name` + расширение режима, `cl_id` не меняется.
- `none`: G-файл лежит как файл-ссылка `<имя>.gdoc.url` (внутри `fileId` и URL). B остаётся файлом. Запасной режим, пользователю не нужен. Правки ссылок не синхронизируются. [решение]
- Новый локальный файл всегда B. В режиме `office` новый `.docx` на диске выгружается как обычный файл, не как G. [решение; Insync так же: `New_Word.docx` остался B]
- Определение изменения G: локально сравнивать `mtime` и размер с тем, что записали сами (`fs_items`); в облаке сравнивать `version` (и `modifiedTime`). Хеш и размер экспорта не использовать.
- После выгрузки локального G: по умолчанию экспорт НЕ перекачивается, локальные байты остаются как есть, `mtime` ставится из `modifiedTime` ответа. Insync перекачивает и подменяет файл; это приводит к потере форматирования редактора. [решение, открытый вопрос 3]
- Смена режима: заблокировать на время прохода, сначала выгрузить ожидающие правки, потом перекачать все G-узлы под новым расширением, старые файлы отправить в корзину ОС (не удалять насовсем, в отличие от Insync). Экспорт в ODF тяжёлый (встроенные шрифты, до 3 МБ на документ): скачивать только по смене `version`.

## 6. БД (SQLite, WAL)
```sql
PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;
CREATE TABLE accounts(id INTEGER PRIMARY KEY, email TEXT NOT NULL UNIQUE, root_dir TEXT NOT NULL,
  doc_mode TEXT NOT NULL DEFAULT 'office' CHECK(doc_mode IN ('office','opendocument','none')),
  page_token TEXT, state TEXT NOT NULL DEFAULT 'ok', added_at INTEGER NOT NULL);
CREATE TABLE nodes(id INTEGER PRIMARY KEY AUTOINCREMENT,
  account_id INTEGER NOT NULL REFERENCES accounts ON DELETE CASCADE,
  parent_id INTEGER REFERENCES nodes(id) ON DELETE RESTRICT,
  sync INTEGER NOT NULL DEFAULT 0);                 -- 1: синхронизируется
CREATE INDEX nodes_parent ON nodes(parent_id);
CREATE TABLE fs_items(node_id INTEGER PRIMARY KEY REFERENCES nodes ON DELETE CASCADE,
  name TEXT NOT NULL, kind TEXT NOT NULL CHECK(kind IN ('file','dir')),
  mtime_ns INTEGER NOT NULL, size INTEGER NOT NULL, md5 TEXT);   -- снимок диска на момент последней синхронизации
CREATE TABLE cl_items(node_id INTEGER PRIMARY KEY REFERENCES nodes ON DELETE CASCADE,
  cl_id TEXT NOT NULL UNIQUE, name TEXT NOT NULL,
  kind TEXT NOT NULL CHECK(kind IN ('folder','file','gdoc','shortcut','other')),
  mime TEXT NOT NULL, modified_ms INTEGER NOT NULL, version INTEGER, md5 TEXT, size INTEGER);
CREATE TABLE uploads(node_id INTEGER PRIMARY KEY REFERENCES nodes ON DELETE CASCADE,
  session_uri TEXT NOT NULL, offset INTEGER NOT NULL, started_at INTEGER NOT NULL);
CREATE TABLE deferred(node_id INTEGER NOT NULL REFERENCES nodes ON DELETE CASCADE,
  kind TEXT NOT NULL, stash_path TEXT, detected_at INTEGER NOT NULL);  -- отложенные решения пользователя
CREATE TABLE ignore_rules(account_id INTEGER NOT NULL, pattern TEXT NOT NULL);
CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);     -- в т.ч. политика по четырём видам конфликта
```
- Снимки `fs_items` и `cl_items` хранят состояние на момент последней синхронизации. Текущее состояние сравнивается с ними. [наблюдение: так устроен Insync]
- Идентификатор файла — `cl_id` и путь, не inode. [наблюдение]
- Ограничения: `ON DELETE RESTRICT` на родителе, `CASCADE` на снимках. [наблюдение]
- Токены в БД нет.

## 7. Движок
Для каждого узла три состояния: база (снимки), локальное, облачное. Каждое из локального и облачного: нет / не изменено / изменено.

**Определение изменений**
- Локально: сначала `mtime_ns` + `size`; для B при расхождении считать md5 и сравнивать с `cl_items.md5`. Для G сравнивать только с тем, что записали сами.
- Облако: `changes.list`; для G — `version`, для B — `md5Checksum`; rename и move — по `name` и `parents`.
- `inotify` (крейт `notify`): ловить `IN_MOVED_TO` и `IN_CLOSE_WRITE`; правка редактором приходит как rename поверх. Дебаунс 500 мс. Подавление эха: запоминать `(путь, size, mtime_ns)` того, что записали сами.
- Опрос облака каждые 30–60 с и по сигналу.

**Операции** (все по `cl_id`, один и тот же узел)
- Создание на диске → `files.create`; создание в облаке → скачать. Папки так же.
- Rename и move в обе стороны → `files.update` (`name`, `addParents`/`removeParents`) или `rename` на диске.
- Удаление локальное → `trashed:true`. Удаление в облаке → корзина ОС (крейт `trash`). Узел удаляется из БД.
- Защита: если за проход удаляется больше 20% узлов или больше 100 файлов, остановиться и спросить.

**Скачивание**: во временный файл рядом, затем `rename`; mtime из `modifiedTime` Drive (для G) через `utimensat`; для B mtime остаётся локальным.

**Конфликты**: четыре вида, как у Insync. Политика на вид: `ask` (по умолчанию) / `keep_local` / `keep_cloud` / `keep_both`.
- Перед любой перезаписью облачного G сохранить его экспорт в `<root>/.conflicts/<имя> (облако <дата>).<ext>`. [решение; у Insync облачная правка пропадает]
- `keep_both` (нашe дополнение): локальный файл остаётся, облачная версия скачивается рядом с суффиксом.
- Состояние «ждёт решения» хранить в `deferred`; конфликт вычисляется из снимков при каждом проходе. [наблюдение: у Insync нет таблицы конфликтов]

**Прочее**: дубликаты имён в Drive (суффикс `(2)`), регистр (Linux чувствителен, Drive нет), символические ссылки (политика в п. 10), выборочная синхронизация флагом `nodes.sync` с наследованием вниз.

## 8. Архитектура
Cargo workspace:
- `core` (lib): `auth`, `drive`, `db`, `engine`, `watcher`, `ignore`.
- `daemon` (bin): `tokio`, JSON-RPC через Unix-сокет, один процесс на пользователя.
- `ui` (bin): GTK 4 + libadwaita (`gtk4`, `libadwaita`), только клиент сокета. Вкладки: Sync, Conflicts, Errors, Selective sync, Settings. Диалог конфликта с вариантами «локальная / облачная / обе».
- Крейты: `tokio`, `reqwest`, `rusqlite`, `notify`, `keyring`, `ignore`, `trash`, `serde`, `tracing`, `wiremock` (тесты).

## 9. Проверки
- Юнит-тесты движка на таблицу решений (база / локальное / облако × нет / не изменено / изменено), включая все четыре вида конфликта.
- Моки Drive на `wiremock`: список, changes, resumable upload (обрыв и продолжение), 429/5xx, `invalid_grant`.
- Round-trip `docx` ↔ Google Doc на тестовом аккаунте: потеря форматирования, `version`, эхо.
- Смена `doc_mode`: нет потери локальных правок, старые файлы в корзине.
- Эхо: после загрузки ничего не перекачивается.

## 10. Открытые вопросы
1. Пользователь согласен завести свой Desktop client id в Google Cloud Console? (иначе вход невозможен)
2. Drawings, Forms, Sites, ярлыки (`shortcut`): синхронизировать как ссылки или пропускать.
3. После выгрузки G перекачивать экспорт (как Insync) или нет (по умолчанию нет).
4. Политика символических ссылок: пропускать, следовать, хранить как ссылки.
5. Что Drive делает с форматированием при `files.update` G-документа файлом `docx`. [проверить на тестовом аккаунте]
6. Режим `none`: какой точно формат ссылки; создание документов на диске в этом режиме.
7. Общие диски, несколько родителей, квоты, поведение без сети, крупные файлы.
8. Значения флагов Insync (`sync_flags`, `cl_flags`, `fs_flags`), тип `S`, значение `EXPORT_OPTION` для «без конвертации» — нужны только если захотим читать БД Insync.

## 11. Порядок работ
1. `db` + тесты (схема, снимки).
2. `engine` на моках: сначала таблица решений без сети.
3. `drive` на `wiremock`.
4. `auth` (PKCE).
5. `watcher`.
6. `daemon`.
7. `ui`.
