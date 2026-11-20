# Другие облака: схема работы (Dropbox, OneDrive)

Документ составлен 2026-11-20 перед работой. Это проект, а не описание готового. По мере реализации разделы «Состояние» и «Решения» обновлять. Цель: тот же двусторонний синк, те же конфликты, корзина, игнор-правила и интерфейс, но для Dropbox и OneDrive рядом с Google Drive, в том числе несколько аккаунтов одновременно.

## 1. Что привязано к Google сейчас (разбор кода)

| Место | Привязка |
|---|---|
| `src/drive.rs` (277 строк) | Запросы к Drive API v3, `Item` с `mime` Google, `md5`, `version`, `head_rev_ms`; экспорт Google-документов; `FIELDS`, `FOLDER`, `SHORTCUT` |
| `src/push.rs` (180) | Создание, обновление, переименование, копия, корзина через Drive API |
| `src/cache.rs` (189) | Полный листинг и лента изменений (`startPageToken`, `changes`), кеш в `drive_cache`, токен в `accounts.page_token` |
| `src/auth.rs` (295), `src/web/google.rs`, `src/cli/account.rs` | OAuth Google (клиент `client.json` типа «Desktop app», PKCE, `token.json`) |
| `src/tree.rs` | Корень Drive (`root_id`), имена, дерево |
| `src/sync.rs` | `fetch` (скачивание и экспорт), `head_revision_ms` (правки Google-документов), сравнение по md5, везде `drive::Item` |
| `src/db.rs`, `src/state.rs` | `accounts` с единственной строкой `id=1`; в 10+ местах `WHERE id=1`; у `links` нет `account_id`, `drive_path` уникален глобально |
| `src/config.rs`, `src/web/*`, `src/tray.rs`, `src/cli/*` | Один `client.json` и один `token.json`; `signed_in` это «есть token.json» |

Вывод: сетевая часть компактна (около 900 строк), а основная привязка это **один аккаунт** и **md5 + MIME Google** в движке. Движок решений (`engine.rs`) и локальная сторона (`scan.rs`, `apply.rs`, `watch.rs`) от облака почти не зависят.

## 2. Что известно о Dropbox и OneDrive (сверено с документацией 2026-11-20)

| | Google Drive (есть) | Dropbox | OneDrive (Microsoft Graph) |
|---|---|---|---|
| Идентификатор | `id` | `id:…` (и путь; регистр пути не различается) | `id` (и путь; регистр не различается) |
| Лента изменений | `changes` + `startPageToken` | `files/list_folder` с `recursive` и курсор, затем `list_folder/continue`; курсор может стать недействительным, тогда полный листинг заново | `delta` + `@odata.deltaLink`; удаления приходят как `deleted` |
| Хеш содержимого | `md5Checksum` | `content_hash`: SHA-256 от склейки SHA-256 блоков по 4 МиБ (считается и локально) | `quickXorHash` (base64): единственный, гарантированный и в личном, и в рабочем аккаунте; `sha1Hash` не гарантирован; у файлов в 0 байт может не быть |
| Время изменения | `modifiedTime` | `client_modified` (можно задать при загрузке), `server_modified` | `lastModifiedDateTime` (можно задать при загрузке) |
| Корзина | `trashed` | удаление уходит в «Удалённые файлы» (восстановление 30 дней) | корзина OneDrive |
| Загрузка | resumable upload | `files/upload` до 150 МБ, дальше `upload_session` | PUT до 4 МБ, дальше `createUploadSession` |
| Особенности | Google-документы без хеша, экспорт, ярлыки | Paper-документы; общие папки (mounted) | Личные и рабочие аккаунты разные; SharePoint вне объёма |
| OAuth | клиент «Desktop app» с секретом | приложение в App Console, PKCE без секрета, `token_access_type=offline` | регистрация приложения в Microsoft Entra, публичный клиент, PKCE, `offline_access` |

Источники сверки: страница `hashes resource type` Microsoft Graph, обсуждение rclone про `quickXorHash`, описание `content_hash` и `list_folder/continue` Dropbox (проверить ещё раз по официальной документации перед кодом: ограничения API меняются).

## 3. Предлагаемое устройство

**Провайдер** (модуль `src/provider/`, трейт `Provider`), по одному объекту на аккаунт:

```rust
pub trait Provider: Send {
    fn kind(&self) -> &'static str;                 // "google" | "dropbox" | "onedrive"
    fn hash_kind(&self) -> HashKind;                // Md5 | DropboxContent | QuickXor
    fn account_label(&self) -> Result<String, String>;          // почта или имя
    fn root_id(&self) -> Result<String, String>;
    fn list_all(&self, page: Option<&str>) -> Result<(Vec<Item>, Option<String>), String>;
    fn start_cursor(&self) -> Result<String, String>;
    fn changes(&self, cursor: &str) -> Result<Changes, String>;   // Changes: изменения, следующая страница, новый курсор
    fn download(&self, it: &Item, out: &mut dyn Write) -> Result<u64, String>;
    fn export(&self, it: &Item, mode: &str, out: &mut dyn Write) -> Result<Option<u64>, String>; // None: типа нет (не Google)
    fn create_folder(&self, name: &str, parent: &str) -> Result<Item, String>;
    fn create_file(&self, name: &str, parent: &str, path: &Path) -> Result<Item, String>;
    fn update_content(&self, it: &Item, path: &Path) -> Result<Item, String>;
    fn rename_move(&self, it: &Item, name: Option<&str>, parent: Option<&str>) -> Result<Item, String>;
    fn trash(&self, it: &Item) -> Result<(), String>;
    fn head_revision_ms(&self, it: &Item) -> Result<Option<i64>, String>;  // только Google-документы, иначе None
}
```

- `Item.md5` переименовать в `hash`, добавить `Item.kind: ItemKind` (Folder, File, GoogleDoc, Shortcut) вместо проверок MIME Google; в БД колонка `md5` остаётся (миграция только переименует по смыслу, значения те же), в сравнении (`db::same`) учитывается `hash_kind` аккаунта.
- Локальный хеш (`scan.rs`, `apply.rs`) считается алгоритмом провайдера: `HashKind::local_hash(path)` (md5, content_hash Dropbox, quickXor). Проверка после скачивания та же (`expect_hash`).
- Google-специфика (`gdoc_same`, `head_revision_ms`, экспорт, ярлыки) остаётся внутри провайдера Google и за флагом `ItemKind::GoogleDoc`; для других провайдеров ветка просто не включается.
- Регистр: Dropbox и OneDrive не различают регистр, Linux различает. Два файла `A.txt` и `a.txt` в одной папке облака невозможны, а локально возможны: загрузка второго даёт конфликт имён у провайдера. Решение: такой случай не загружать, писать в журнал как ошибку имени (как сейчас с запрещёнными символами).

**Несколько аккаунтов.** Схема БД v9: `accounts(provider TEXT, label TEXT, …)` (сейчас `email`), `links.account_id`, уникальность `drive_path` в пределах аккаунта (`UNIQUE(account_id, drive_path)`), `drive_cache` и `page_token` уже привязаны к `acc`. Файлы входа: `~/.config/culumbus/accounts/<id>/token.json` и `client.json` (для Google; у Dropbox и OneDrive ключ приложения, вшитый или заданный пользователем). Миграция: существующий аккаунт 1 это Google, его `token.json` и `client.json` переезжают в `accounts/1/` (с резервной копией, как у миграции имени). Проход демона обходит аккаунты по очереди, у каждого свой токен доступа и свои ошибки.

**Интерфейс и CLI.** Раздел «Облака» в «Настройках» уже зарезервирован («Позже сюда добавятся WebDAV, Dropbox и OneDrive»). На экране «Папки» дерево по аккаунтам (вкладка или выбор вверху). `culumbus login --provider dropbox|onedrive|google`, `culumbus add "Папка" --account <id|метка>`, `culumbus accounts`. Тексты нейтральные («облако», не «Drive»): часть уже так.

### Как это выглядит (решено с пользователем 2026-11-20, набросок в чате)

- **Боковая панель:** под разделами группа «Облака»: список аккаунтов с значком облака, короткой подписью и точкой состояния (зелёная: работает, жёлтая: нужен вход, красная: ошибка); внизу «Добавить облако». Клик по облаку открывает «Папки» на его вкладке. Карточка внизу панели («Google Drive, вход выполнен») заменяется этим списком.
- **«Папки»:** вверху вкладки «Все», затем по одной на аккаунт («Google · me@gmail.com», «Dropbox · wlad»). Вкладка «Все»: плоский список всех связей с значком облака и состоянием. Вкладка аккаунта: дерево этого облака с галочками, как сейчас; выбор локальной папки и «Применить» работают в пределах аккаунта.
- **«Состояние» и «Журнал»:** общая сводка по всем облакам; у связи и у события значок облака; в «Журнале» фильтр по облаку рядом с существующими фильтрами.
- **«Настройки» → «Облака»:** список аккаунтов (метка, облако, состояние), кнопки «Войти заново», «Выйти», «Убрать аккаунт» (связи и файлы остаются), «Добавить облако» (Google, Dropbox, OneDrive). Ключи Google остаются в «Подключение Google».
- **Значок в трее:** худшее состояние среди аккаунтов (проблема в одном даёт красную метку), в подсказке имя облака с проблемой.
- Не решено, решить к фазе 1: можно ли подключить два аккаунта одного облака (два Google, два Dropbox): схема это допускает, интерфейс по умолчанию тоже.

## 4. Что нужно от пользователя (без этого не проверить вживую)

1. **Аккаунты для проверки.** Dropbox и OneDrive (личный и/или рабочий); тестовые папки создаются отдельно, как у Google (`culumbus-sync-test`). У меня нет доступа к ним: коннектора Dropbox или OneDrive здесь нет, проверка потребует ручных шагов пользователя либо отдельных ключей API.
2. **Регистрация приложений.** Dropbox: App Console, тип «Scoped access», «Full Dropbox», права `files.metadata.read/write`, `files.content.read/write`, `account_info.read`, redirect `http://127.0.0.1:<порт>/`. Microsoft: Entra ID, «App registrations», платформа «Mobile and desktop» с redirect `http://localhost`, поддерживаемые типы аккаунтов «личные и рабочие», права Microsoft Graph `Files.ReadWrite`, `offline_access`, `User.Read`. Идентификаторы приложений не секрет (публичный клиент с PKCE), их можно вшить в программу, как ключ Google нельзя (секрет клиента Google пользователь вводит свой).
3. Решение, нужны ли рабочие аккаунты и SharePoint (по умолчанию нет: только личные и OneDrive for work без SharePoint-библиотек).

## 5. Порядок работы (фазы)

| Фаза | Что | Проверка |
|---|---|---|
| 0 | Трейт `Provider`, Google за ним, `hash`/`ItemKind` вместо `md5`/MIME. **Поведение не меняется.** | Существующие 83 теста; живой прогон на `culumbus-sync-test` через коннектор Google Drive (как 2026-11-20) |
| 1 | Схема v9 (много аккаунтов), перенос файлов входа, `--account`, раздел «Облака» | Тесты миграции, временный демон с двумя аккаунтами Google (если есть второй) или с поддельным провайдером в тестах |
| 2 | Dropbox: OAuth PKCE, `list_folder`, курсор, загрузка и сессии, `content_hash` | Тесты разбора ответов; живой прогон на аккаунте пользователя |
| 3 | OneDrive: OAuth, `delta`, загрузка и сессии, `quickXorHash` | Те же |
| 4 | Справка, переводы (en, de), пакеты, README | Тест покрытия строк (`every_interface_string_is_translated`) |

Фаза 0 безопасна для пользователя и нужна при любом исходе; её можно делать до получения аккаунтов. Для фаз 2 и 3 нужен пункт 4.1 и 4.2.

## 6. Риски и неясное

- Лимиты запросов (особенно Dropbox, OneDrive) и повторы при 429: нужна единая обёртка с повтором по `Retry-After`.
- Недействительный курсор Dropbox и истёкший `deltaLink` OneDrive: откат на полный листинг (в кеше уже есть `force_full`).
- Хеш OneDrive у файлов в 0 байт может отсутствовать: сравнивать по размеру.
- `quickXorHash` и `content_hash` считаются локально на каждом изменённом файле: на больших файлах это время; кешируется в `local` (как md5 сейчас, по `mtime`+`size`+`ino`).
- Время изменения: у Dropbox и OneDrive можно задать при загрузке, у Google тоже; в сравнении оставить допуск `TIME_TOLERANCE_MS`.
- Общие папки и «в этом аккаунте чужие файлы»: первое издание только собственные файлы аккаунта.
- Юридическое: ключи приложений Dropbox и Microsoft привязаны к владельцу приложения; для публичного выпуска нужна проверка приложения (Microsoft: верификация издателя, Dropbox: рабочий режим). Пока репозиторий приватный, достаточно режима разработки (до 500 пользователей Dropbox, личные аккаунты Microsoft).

## 7. Состояние и решения

- 2026-11-20: схема составлена, код не менялся.
- Решения пользователя (2026-11-20): Dropbox и OneDrive нужны; первым Dropbox, потом OneDrive; тестовые аккаунты Dropbox и OneDrive есть (на этом компьютере вход ещё не выполнен, программа откроет окно входа сама); регистрация приложений: подскажу по шагам, когда дойдём до Dropbox; раскладка интерфейса как на наброске, «Состояние» и «Журнал» общие.
- **Фаза 1, шаг 1.1 сделан в `master`** (не выпущен): схема БД 9 (`accounts.provider/label`, `UNIQUE(provider,email)`, `links.account_id`, `UNIQUE(account_id,drive_path)`, `events.account_id`, `drive_cache.account_id`), автоматическая копия базы перед миграцией (`state.db.bak-before-schema9`, `VACUUM INTO`, не перезаписывается), миграция в одной транзакции с проверкой ссылок, `Link.account_id`, `config::default_account`, кеш листинга по аккаунтам (`cache::*` принимают `acc`). Поведение для одного аккаунта прежнее. Проверено: 85 тестов (в том числе миграция схемы 8 -> 9 на подготовленной базе и две учётные записи с одинаковыми id в кеше) и **миграция на снимке настоящей базы пользователя** (21 связь, 4685 узлов, 24138 строк кеша, 5 событий, 5 отметок: всё на месте, `foreign_key_check` пуст). **Дальше:** 1.2 файлы входа по аккаунтам и перенос; 1.3 демон, настройки, CLI и веб-API работают с выбранным аккаунтом (сейчас `default_account`); 1.4 интерфейс («Облака», вкладки).
- Код, фаза 0, часть A **сделана в `master`** (не выпущена): `src/provider.rs` (интерфейс `Provider`, адаптер `Google`), движок (`sync.rs`: `fetch`, `rev_for`, `do_move`, `exec_step`, `Pass.p`), кеш (`cache::refresh`) и CLI ходят в облако только через него; поведение прежнее. Проверено: 83 теста и живой прогон на настоящем Drive (временный демон с копией входа в `/tmp`, папка `culumbus-provider-test` через коннектор): загрузка, скачивание, правка, удаление в обе стороны, переименование в облаке, конфликт `ask` и `resolve`. Копия входа и тестовые данные удалены. **Фаза 0, часть B сделана в `master`** (не выпущена): `src/hash.rs` (`HashKind`, `Hasher`, `hash_file`; пока только `Md5`), `Provider::hash_kind()`, `Item.md5` переименован в `Item.hash` (в БД колонки по-прежнему `md5`: унаследованное имя, хранят хеш провайдера; менять не стали, чтобы не делать миграцию ради имени), проверка скачанного (`apply::store*` принимает `HashKind`, ошибка `hash mismatch`) и сравнение «одинаково с обеих сторон» (`same_content`) идут по алгоритму провайдера. **Решение вместо `ItemKind`:** отдельный тип не вводим; словарь типов остаётся прежним (`drive::FOLDER` для папок любого облака, `SHORTCUT`, MIME Google-документов), другие провайдеры сопоставляют свои типы с ним: папка это `drive::FOLDER`, файл это настоящий MIME или `application/octet-stream`; `is_gdoc()` для них всегда ложно. Тесты: 84; живой прогон на настоящем Drive (принятие одинакового файла, конфликт, скачивание с проверкой хеша). **Фаза 0 закончена.** Дальше фаза 1 (много аккаунтов) и Dropbox.
